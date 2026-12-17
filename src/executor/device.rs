use alloc::boxed::Box;
#[cfg(any(feature = "dns", feature = "tcp"))]
use alloc::vec::Vec;
use core::net::{IpAddr, Ipv6Addr};

use smoltcp::iface::{Config, Interface, SocketSet};
#[cfg(feature = "net-trace")]
use smoltcp::phy::Tracer;
use smoltcp::phy::{Device, Medium};
#[cfg(feature = "write-pcap-file")]
use smoltcp::phy::{PcapMode, PcapWriter};
#[cfg(feature = "dhcpv4")]
use smoltcp::socket::dhcpv4;
#[cfg(feature = "dns")]
use smoltcp::socket::dns;
use smoltcp::wire::{EthernetAddress, HardwareAddress, IpAddress, IpCidr};

use super::network::{NetworkInterface, NetworkState};
use crate::arch::kernel::systemtime;
#[cfg(feature = "write-pcap-file")]
use crate::drivers::Driver;
#[cfg(any(
	all(target_arch = "riscv64", feature = "gem-net", not(feature = "pci")),
	feature = "rtl8139",
	feature = "virtio-net",
	feature = "write-pcap-file"
))]
use crate::drivers::net::NetworkDevice;
use crate::drivers::net::NetworkDriver;
use crate::env::{self, IpAddrConfig, interface_configs};

cfg_select! {
	any(
		all(target_arch = "riscv64", feature = "gem-net", not(feature = "pci")),
		feature = "rtl8139",
		feature = "virtio-net",
	) => {
		use hermit_sync::SpinMutex;

		pub(crate) static NETWORK_DEVICE: SpinMutex<Option<NetworkDevice>> = SpinMutex::new(None);
	}
	_ => {
		use crate::drivers::net::loopback::LoopbackDriver;
	}
}

fn mac_to_eui64(mac: [u8; 6]) -> u64 {
	let mut bytes = [0u8; 8];

	bytes[0] = mac[0] ^ 0x02;
	bytes[1] = mac[1];
	bytes[2] = mac[2];
	bytes[3] = 0xff;
	bytes[4] = 0xfe;
	bytes[5] = mac[3];
	bytes[6] = mac[4];
	bytes[7] = mac[5];

	u64::from_be_bytes(bytes)
}

fn mac_to_link_local(mac: [u8; 6]) -> Ipv6Addr {
	if mac == [0, 0, 0, 0, 0, 0] {
		return Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 1);
	}

	let interface_id = mac_to_eui64(mac);

	Ipv6Addr::new(
		0xfe80,
		0,
		0,
		0,
		(interface_id >> 48) as u16,
		(interface_id >> 32) as u16,
		(interface_id >> 16) as u16,
		interface_id as u16,
	)
}

impl<'a> NetworkInterface<'a> {
	pub(crate) fn create() -> NetworkState<'a> {
		cfg_select! {
			any(
				all(target_arch = "riscv64", feature = "gem-net", not(feature = "pci")),
				feature = "rtl8139",
				feature = "virtio-net",
			) => {
				#[cfg_attr(
					any(feature = "net-trace", feature = "write-pcap-file"),
					expect(unused_mut)
				)]
				let Some(mut device) = NETWORK_DEVICE.lock().take() else {
					return NetworkState::InitializationFailed;
				};
			}
			_ => {
				#[cfg_attr(
					any(feature = "net-trace", feature = "write-pcap-file"),
					expect(unused_mut)
				)]
				let mut device = LoopbackDriver::new();
			}
		}

		let mac = device.get_mac_address();

		#[cfg_attr(feature = "net-trace", expect(unused_mut))]
		#[cfg(feature = "write-pcap-file")]
		let mut device = {
			let default_name = NetworkDevice::get_name();
			PcapWriter::new(
				device,
				pcap_writer::FileSink::new(default_name),
				PcapMode::Both,
			)
		};

		#[cfg(feature = "net-trace")]
		let mut device = Tracer::new(device, |timestamp, printer| trace!("{timestamp} {printer}"));

		let ethernet_addr = EthernetAddress(mac);
		let hardware_addr = HardwareAddress::Ethernet(ethernet_addr);

		info!("MAC address: {hardware_addr}");
		let capabilities = device.capabilities();
		info!("{:?}", capabilities.checksum);
		info!("MTU: {} bytes", capabilities.max_transmission_unit);

		// use the current time based on the wall-clock time as seed
		let mut config = Config::new(hardware_addr);
		config.random_seed = systemtime::now_micros() / 1_000_000;
		if capabilities.medium == Medium::Ethernet {
			config.hardware_addr = hardware_addr;
		}

		let mut iface = Interface::new(config, &mut device, crate::executor::network::now());
		#[cfg_attr(all(not(feature = "dhcpv4"), not(feature = "dns")), expect(unused_mut))]
		let mut sockets = SocketSet::new(vec![]);

		// FIXME: We only support one DHCP handle, but that's currently okay
		// because we only support DHCPv4 and a single interface for now
		#[cfg(feature = "dhcpv4")]
		let mut dhcp_handle = None;

		if env::var("HERMIT_IP").is_some()
			|| env::var("HERMIT_GATEWAY").is_some()
			|| env::var("HERMIT_MASK").is_some()
		{
			warn!(
				"HERMIT_IP, HERMIT_GATEWAY and HERMIT_MASK were removed in favor of the ip= parameter and have no effect anymore"
			);
		}

		let if_configs = interface_configs();

		#[cfg(feature = "dns")]
		let mut dns_servers = Vec::new();

		for if_config in if_configs {
			match if_config.ip_and_gateway {
				IpAddrConfig::None => {}
				#[cfg(feature = "dhcpv4")]
				IpAddrConfig::Dhcp => {
					dhcp_handle = Some(sockets.add(dhcpv4::Socket::new()));
				}
				IpAddrConfig::Static {
					ip_and_netmask,
					gateway,
				} => {
					info!("IP address: {ip_and_netmask}");

					// We must always configure an IPv6 link local for IPv6 to work
					if let IpCidr::Ipv6(_) = ip_and_netmask
						&& iface.ipv6_addr().is_none()
					{
						// FIXME: Ideally we would generate a link-local using a persistent random identifier in accordance with RFC7217,
						// but we currently have no way to persistently store this secret, so we use the MAC address
						iface.update_ip_addrs(|ip_addrs| {
							ip_addrs
								.push(IpCidr::new(IpAddress::from(mac_to_link_local(mac)), 64))
								.unwrap();
						});
					}

					iface.update_ip_addrs(|ip_addrs| {
						ip_addrs.push(ip_and_netmask).unwrap();
					});

					if let Some(gateway) = gateway {
						info!("Gateway:    {gateway}");

						match gateway {
							IpAddr::V4(gateway_v4) => {
								iface
									.routes_mut()
									.add_default_ipv4_route(gateway_v4)
									.unwrap();
							}
							IpAddr::V6(gateway_v6) => {
								iface
									.routes_mut()
									.add_default_ipv6_route(gateway_v6)
									.unwrap();
							}
						}
					}

					#[cfg(feature = "dns")]
					{
						if let Some(dns0) = if_config.dns0 {
							dns_servers.push(dns0.into());
						}
						if let Some(dns1) = if_config.dns1 {
							dns_servers.push(dns1.into());
						}
					};
				}
			}
		}

		#[cfg(feature = "dns")]
		let dns_handle = {
			let dns_socket = dns::Socket::new(&dns_servers, vec![]);
			Some(sockets.add(dns_socket))
		};

		NetworkState::Initialized(Box::new(Self {
			iface,
			sockets,
			device,
			#[cfg(feature = "dhcpv4")]
			dhcp_handle,
			#[cfg(feature = "dns")]
			dns_handle,
			#[cfg(all(feature = "dhcpv4", feature = "dns"))]
			configured_dns_servers: dns_servers,
			#[cfg(feature = "tcp")]
			closing_tcp_handles: Vec::new(),
		}))
	}
}

#[cfg(feature = "write-pcap-file")]
pub(in crate::executor) mod pcap_writer {
	use core::fmt::Write as _;

	use embedded_io::Write as _;
	use smoltcp::phy::PcapSink;

	use crate::errno::Errno;
	use crate::fs::File;

	/// Sink for packet captures. If the file Option is None, the writes are ignored.
	/// This is useful when we fail to create the sink file at runtime.
	pub struct FileSink(Option<File>);

	impl FileSink {
		pub(super) fn new(device_name: &str) -> Self {
			let (parent, file_prefix, extension) = parse_path(device_name);
			let mut path = format!("{parent}/{file_prefix}");
			let base_len = path.len();
			for i in 1.. {
				if let Some(extension) = extension {
					path.push('.');
					path.push_str(extension);
				}
				match File::create_new(path.as_str()) {
					Ok(file) => {
						info!("The packet capture will be written to '{path}'.");
						return Self(Some(file));
					}
					Err(Errno::Exist) => {
						path.truncate(base_len);
						write!(&mut path, " ({i})").unwrap();
					}
					Err(e) => {
						if e == Errno::Noent {
							error!("'{parent}/' does not exist. Is it mounted?");
						}
						error!(
							"Error {e:?} encountered while creating the pcap file. No pcap file will be written."
						);
						break;
					}
				}
			}
			Self(None)
		}
	}

	fn parse_path(device_name: &str) -> (&str, &str, Option<&str>) {
		let mut parent = "/root";
		let mut file_prefix = device_name;
		let mut extension = Some("pcap");

		if let Some(path) = crate::env::var("HERMIT_PCAP_PATH").filter(|var| !var.is_empty()) {
			let file_name = if let Some((l, r)) = path.rsplit_once('/') {
				parent = l;
				if r.is_empty() { None } else { Some(r) }
			} else {
				Some(path.as_str())
			};

			if let Some(file_name) = file_name {
				(file_prefix, extension) = if let Some((l, r)) = file_name.rsplit_once('.')
					&& !l.is_empty()
				{
					(l, Some(r))
				} else {
					(file_name, None)
				}
			};
		}
		(parent, file_prefix, extension)
	}

	impl PcapSink for FileSink {
		fn write(&mut self, data: &[u8]) {
			let Some(file) = self.0.as_mut() else {
				trace!("No file to write packet capture.");
				return;
			};

			if let Err(err) = file.write(data) {
				error!("Error while writing to the pcap file: {err}");
			}
		}

		fn flush(&mut self) {
			let Some(file) = self.0.as_mut() else {
				trace!("No file to write packet capture.");
				return;
			};

			if let Err(err) = file.flush() {
				error!("Error while flushing the pcap file: {err}");
			}
		}
	}
}
