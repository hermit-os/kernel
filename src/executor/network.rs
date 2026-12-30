use alloc::boxed::Box;
#[cfg(any(feature = "dns", feature = "tcp", feature = "udp"))]
use alloc::vec::Vec;
use core::future;
use core::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use core::task::Poll;

use hermit_sync::InterruptTicketMutex;
use smoltcp::iface::{PollResult, SocketHandle, SocketSet};
#[cfg(feature = "tcp")]
use smoltcp::phy::Device;
use smoltcp::socket::AnySocket;
#[cfg(feature = "dhcpv4")]
use smoltcp::socket::dhcpv4;
#[cfg(feature = "dns")]
use smoltcp::socket::dns::{self, GetQueryResultError, QueryHandle};
#[cfg(feature = "tcp")]
use smoltcp::socket::tcp;
#[cfg(feature = "udp")]
use smoltcp::socket::udp;
use smoltcp::time::{Duration, Instant};
#[cfg(feature = "dns")]
use smoltcp::wire::{DnsQueryType, IpAddress};
#[cfg(feature = "dhcpv4")]
use smoltcp::wire::{IpCidr, Ipv4Address, Ipv4Cidr};

use crate::arch::kernel::systemtime;
#[cfg(feature = "tcp")]
use crate::config::DEFAULT_TCP_BUFFER_SIZE;
use crate::drivers::net::{NetworkDevice, NetworkDriver};
use crate::errno::Errno;
use crate::executor::{WakerRegistration, spawn};
use crate::io;
use crate::scheduler::timer_interrupts::{Source, create_timer};

pub(crate) enum NetworkState<'a> {
	Missing,
	// Never constructed if the kernel is configured for the loopback driver.
	#[allow(dead_code)]
	InitializationFailed,
	Initialized(Box<NetworkInterface<'a>>),
}

#[cfg(any(
	all(target_arch = "riscv64", feature = "gem-net", not(feature = "pci")),
	feature = "rtl8139",
	feature = "virtio-net",
))]
pub(crate) fn network_handler() {
	// It is possible for us to receive interrupts before we are done with initializing the network interface.
	// This may for example be caused by an interrupt that was meant for the filesystem driver.
	if let Ok(nic) = NIC.lock().as_nic_mut() {
		nic.handle_interrupt();
	}
}

#[cfg(all(
	feature = "virtio-net",
	not(feature = "rtl8139"),
	feature = "pci",
	target_arch = "x86_64"
))]
pub(crate) fn network_device_configuration_handler() {
	if let Ok(nic) = NIC.lock().as_nic_mut() {
		nic.handle_device_configuration_interrupt();
	}
}

impl<'a> NetworkState<'a> {
	pub fn as_nic_mut(&mut self) -> Result<&mut NetworkInterface<'a>, &'static str> {
		match self {
			NetworkState::Initialized(nic) => Ok(nic),
			_ => Err("Network is not initialized!"),
		}
	}
}

pub(crate) type Handle = SocketHandle;

static LOCAL_ENDPOINT: AtomicU16 = AtomicU16::new(0);
pub(crate) static NIC: InterruptTicketMutex<NetworkState<'_>> =
	InterruptTicketMutex::new(NetworkState::Missing);

type MaybePcapDevice = cfg_select! {
		feature = "write-pcap-file" => {
			smoltcp::phy::PcapWriter<NetworkDevice, crate::executor::device::pcap_writer::FileSink>
		}
		_ => NetworkDevice,
};

type MaybeTracerDevice = cfg_select! {
		feature = "net-trace" => {
			smoltcp::phy::Tracer<MaybePcapDevice>
		}
		_ => MaybePcapDevice,
};

pub(crate) struct NetworkInterface<'a> {
	pub(crate) iface: smoltcp::iface::Interface,
	pub(super) sockets: SocketSet<'a>,
	pub(super) device: MaybeTracerDevice,
	#[cfg(feature = "dhcpv4")]
	pub(super) dhcp_handle: Option<SocketHandle>,
	#[cfg(feature = "dns")]
	pub(super) dns_handle: Option<SocketHandle>,
	#[cfg(all(feature = "dhcpv4", feature = "dns"))]
	pub(super) configured_dns_servers: Vec<IpAddress>,
	/// TCP sockets that the application has closed, but whose connection is
	/// still shutting down. They are removed once they are no longer active,
	/// i.e., in CLOSED or TIME-WAIT.
	#[cfg(feature = "tcp")]
	pub(super) closing_tcp_handles: Vec<SocketHandle>,
}

#[cfg(target_arch = "x86_64")]
fn start_endpoint() -> u16 {
	((unsafe { core::arch::x86_64::_rdtsc() }) % u64::from(u16::MAX))
		.try_into()
		.unwrap()
}

#[cfg(target_arch = "aarch64")]
fn start_endpoint() -> u16 {
	use core::arch::asm;
	let value: u64;

	unsafe {
		asm!(
			"mrs {value}, cntvct_el0",
			value = out(reg) value,
			options(nostack),
		);
	}

	(value % u64::from(u16::MAX)).try_into().unwrap()
}

#[cfg(target_arch = "riscv64")]
fn start_endpoint() -> u16 {
	(riscv::register::time::read64() % u64::from(u16::MAX))
		.try_into()
		.unwrap()
}

#[inline]
pub(crate) fn now() -> Instant {
	Instant::from_micros_const(systemtime::now_micros().try_into().unwrap())
}

#[cfg(feature = "dhcpv4")]
#[derive(Default)]
struct DhcpLease {
	address: Option<Ipv4Cidr>,
	previous_route: Option<smoltcp::iface::Route>,
}

#[cfg(feature = "dhcpv4")]
impl DhcpLease {
	fn clear(self, iface: &mut smoltcp::iface::Interface) {
		if let Some(address) = self.address {
			iface.update_ip_addrs(|addrs| addrs.retain(|addr| *addr != IpCidr::Ipv4(address)));
		}
		iface.routes_mut().remove_default_ipv4_route();
		if let Some(route) = self.previous_route {
			iface.routes_mut().update(|routes| {
				if routes.push(route).is_err() {
					warn!("Unable to restore the default IPv4 route");
				}
			});
		}
	}

	fn install(
		iface: &mut smoltcp::iface::Interface,
		address: Ipv4Cidr,
		router: Option<Ipv4Address>,
	) -> Option<Self> {
		let mut lease = Self::default();
		// A matching static address must outlive this lease.
		if !iface
			.ip_addrs()
			.iter()
			.any(|cidr| cidr.address() == address.address().into())
		{
			iface.update_ip_addrs(|addrs| {
				if addrs.push(IpCidr::Ipv4(address)).is_ok() {
					lease.address = Some(address);
				}
			});
			lease.address?;
		}
		lease.previous_route = iface.routes().get_default_ipv4_route();
		if let Some(router) = router
			&& iface.routes_mut().add_default_ipv4_route(router).is_err()
		{
			warn!("Unable to add the DHCP gateway");
		}
		Some(lease)
	}
}

#[cfg(all(feature = "dhcpv4", feature = "dns"))]
fn append_lease_dns(servers: &mut Vec<IpAddress>, leased: &[Ipv4Address]) {
	for address in leased.iter().copied().map(IpAddress::Ipv4) {
		if !servers.contains(&address) {
			servers.push(address);
		}
	}
}

#[cfg(feature = "dhcpv4")]
async fn dhcpv4_run() {
	let mut current: Option<DhcpLease> = None;
	future::poll_fn(|cx| {
		let Some(mut guard) = NIC.try_lock() else {
			// FIXME: only wake when progress can be made
			cx.waker().wake_by_ref();
			return Poll::Pending;
		};

		let nic = guard.as_nic_mut().unwrap();
		let Some(dhcp_handle) = nic.dhcp_handle else {
			// DHCP enabled at compile time but not configured at runtime
			return Poll::Ready(());
		};

		let socket = nic.sockets.get_mut::<dhcpv4::Socket<'_>>(dhcp_handle);
		socket.register_waker(cx.waker());
		let Some(event) = socket.poll() else {
			return Poll::Pending;
		};

		if let Some(lease) = current.take() {
			lease.clear(&mut nic.iface);
		} else if matches!(event, dhcpv4::Event::Deconfigured) {
			return Poll::Pending;
		}

		#[cfg(feature = "dns")]
		// smoltcp has DNS_MAX_SERVER_COUNT=1, so configured DNS takes precedence
		// and DHCP DNS is only used when no server was configured.
		let mut servers = nic.configured_dns_servers.clone();
		match event {
			dhcpv4::Event::Configured(config) => {
				current = DhcpLease::install(&mut nic.iface, config.address, config.router);
				if current.is_some() {
					info!(
						"DHCP address: {}, gateway: {:?}",
						config.address, config.router
					);
					#[cfg(feature = "dns")]
					{
						append_lease_dns(&mut servers, &config.dns_servers);
					}
				} else {
					warn!("No room for the DHCP address");
				}
				#[cfg(feature = "dns")]
				for (index, server) in config.dns_servers.iter().enumerate() {
					info!("DNS server {index}: {server}");
				}
			}
			dhcpv4::Event::Deconfigured => info!("DHCP lost config!"),
		}
		#[cfg(feature = "dns")]
		if let Some(handle) = nic.dns_handle {
			nic.sockets
				.get_mut::<dns::Socket<'_>>(handle)
				.update_servers(&servers);
		}
		Poll::<()>::Pending
	})
	.await;
}

pub(crate) static NETWORK_WAKER: InterruptTicketMutex<WakerRegistration> =
	InterruptTicketMutex::new(WakerRegistration::new());

/// The core whose executor runs `network_run` (the core that called `init`),
/// or `u32::MAX` if the network has not been initialized.
///
/// Waking the network waker only queues the task on that core's executor. If
/// the core is halted, a socket operation issued on another core would only be
/// processed on the next interrupt, so we also send it a wakeup IPI (#2729).
static NETWORK_CORE: AtomicU32 = AtomicU32::new(u32::MAX);

#[track_caller]
pub(crate) fn wake_network_waker() {
	if log_enabled!(log::Level::Trace) {
		let module = core::panic::Location::caller()
			.file()
			.rsplit('/')
			.map(|m| m.split_once('.').map_or(m, |i| i.0))
			.find(|m| *m != "mod")
			.unwrap();
		trace!(target: module, "Waking network waker");
	}

	NETWORK_WAKER.lock().wake();

	#[cfg(feature = "smp")]
	{
		let core = NETWORK_CORE.load(Ordering::Relaxed);
		if core != u32::MAX && core != crate::arch::kernel::core_local::core_id() {
			crate::arch::kernel::wakeup_core(core);
		}
	}
}

async fn network_run() {
	future::poll_fn(|cx| {
		let Some(mut guard) = NIC.try_lock() else {
			// FIXME: only wake when progress can be made
			cx.waker().wake_by_ref();
			// another task is already using the NIC => don't check
			return Poll::Pending;
		};

		let NetworkState::Initialized(nic) = &mut *guard else {
			return Poll::Ready(());
		};

		let now = now();

		if nic.poll_common(now) == PollResult::SocketStateChanged || cfg!(feature = "idle-poll") {
			// Progress was made or we want to poll when idle.
			cx.waker().wake_by_ref();
		} else {
			// Very likely no progress can be made, so set up a timer interrupt to wake the waker
			NETWORK_WAKER.lock().register(cx.waker());
			nic.set_polling_mode(false);
			if let Some(wakeup_time) = nic.poll_delay(now).map(|d| d.total_micros()) {
				create_timer(Source::Network, wakeup_time);
				trace!("Configured an interrupt for {wakeup_time:?}");
			}
		}

		Poll::Pending
	})
	.await;
}

/// Starts a DNS query, which fails if the network or a DNS server is not available.
#[cfg(feature = "dns")]
pub(crate) fn start_dns_query(name: &str, query_type: DnsQueryType) -> io::Result<QueryHandle> {
	let mut guard = NIC.lock();
	let nic = guard.as_nic_mut().map_err(|_| Errno::Netdown)?;
	let query = nic.start_query(name, query_type)?;
	nic.poll_common(now());
	Ok(query)
}

#[cfg(feature = "dns")]
pub(crate) async fn get_query_result(query: QueryHandle) -> io::Result<Vec<IpAddress>> {
	future::poll_fn(|cx| {
		let Some(mut guard) = NIC.try_lock() else {
			// FIXME: only wake when progress can be made
			cx.waker().wake_by_ref();
			return Poll::Pending;
		};

		let nic = guard.as_nic_mut().map_err(|_| Errno::Netdown)?;
		let socket = nic.get_mut_dns_socket()?;
		match socket.get_query_result(query) {
			Ok(addrs) => {
				let mut ips = Vec::new();
				for x in &addrs {
					ips.push(*x);
				}

				Poll::Ready(Ok(ips))
			}
			Err(GetQueryResultError::Pending) => {
				socket.register_query_waker(query, cx.waker());
				Poll::Pending
			}
			Err(e) => {
				warn!("DNS query failed: {e:?}");
				Poll::Ready(Err(Errno::Noent))
			}
		}
	})
	.await
}

pub(crate) fn init() {
	info!("Try to initialize network!");

	// initialize variable, which contains the next local endpoint
	LOCAL_ENDPOINT.store(start_endpoint(), Ordering::Relaxed);

	let mut guard = NIC.lock();

	*guard = NetworkInterface::create();

	if let NetworkState::Initialized(_) = &mut *guard {
		NETWORK_CORE.store(
			crate::arch::kernel::core_local::core_id(),
			Ordering::Relaxed,
		);
		spawn(network_run());
		#[cfg(feature = "dhcpv4")]
		spawn(dhcpv4_run());
	}
}

/// Returns the size of the send and receive buffer of each TCP socket.
///
/// The size can be set with the environment variable `HERMIT_TCP_BUFFER_SIZE`.
/// The receive buffer bounds the TCP window advertised to the peer and the send
/// buffer bounds the amount of unacknowledged data in flight. Both directly limit
/// the throughput to `buffer size / round-trip time`.
#[cfg(feature = "tcp")]
fn tcp_buffer_size() -> usize {
	static SIZE: hermit_sync::Lazy<usize> = hermit_sync::Lazy::new(|| {
		let Some(value) = crate::env::var("HERMIT_TCP_BUFFER_SIZE") else {
			return DEFAULT_TCP_BUFFER_SIZE;
		};
		match value.parse::<usize>() {
			Ok(size) if size > 0 => size,
			_ => {
				warn!(
					"Invalid HERMIT_TCP_BUFFER_SIZE {value:?}, using default of {DEFAULT_TCP_BUFFER_SIZE} bytes"
				);
				DEFAULT_TCP_BUFFER_SIZE
			}
		}
	});

	*SIZE
}

/// Allocates a socket buffer. The application decides how many sockets exist,
/// so running out of memory must not abort the kernel.
#[cfg(any(feature = "tcp", feature = "udp"))]
fn socket_buffer(size: usize) -> io::Result<Vec<u8>> {
	/// Memory that remains for allocations that cannot fail.
	const HEADROOM: usize = 1 << 20;

	let buffer = Box::<[u8]>::try_new_zeroed_slice(size).map_err(|_| Errno::Nomem)?;
	let headroom = Box::<[u8]>::try_new_uninit_slice(HEADROOM).map_err(|_| Errno::Nomem)?;
	// The compiler would remove the unused allocation.
	drop(core::hint::black_box(headroom));
	Ok(unsafe { buffer.assume_init() }.into_vec())
}

impl<'a> NetworkInterface<'a> {
	#[cfg(feature = "udp")]
	pub(crate) fn create_udp_handle(&mut self) -> io::Result<Handle> {
		let udp_rx_buffer = udp::PacketBuffer::new(
			vec![udp::PacketMetadata::EMPTY; 64],
			socket_buffer(0x10000)?,
		);
		let udp_tx_buffer =
			udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 4], socket_buffer(0x10000)?);
		let udp_socket = udp::Socket::new(udp_rx_buffer, udp_tx_buffer);
		let udp_handle = self.sockets.add(udp_socket);

		Ok(udp_handle)
	}

	#[cfg(feature = "tcp")]
	pub(crate) fn create_tcp_handle(&mut self) -> io::Result<Handle> {
		let buf_size = usize::max(
			tcp_buffer_size(),
			4 * self.device.capabilities().max_transmission_unit,
		);
		let tcp_rx_buffer = tcp::SocketBuffer::new(socket_buffer(buf_size)?);
		let tcp_tx_buffer = tcp::SocketBuffer::new(socket_buffer(buf_size)?);
		let mut tcp_socket = tcp::Socket::new(tcp_rx_buffer, tcp_tx_buffer);
		tcp_socket.set_nagle_enabled(true);
		let tcp_handle = self.sockets.add(tcp_socket);

		Ok(tcp_handle)
	}

	pub(crate) fn poll_common(&mut self, timestamp: Instant) -> PollResult {
		let result = self
			.iface
			.poll(timestamp, &mut self.device, &mut self.sockets);

		#[cfg(feature = "tcp")]
		self.closing_tcp_handles.retain(|&handle| {
			let is_active = self.sockets.get::<tcp::Socket<'_>>(handle).is_active();
			if !is_active {
				self.sockets.remove(handle);
			}
			is_active
		});

		result
	}

	pub(crate) fn poll_delay(&mut self, timestamp: Instant) -> Option<Duration> {
		self.iface.poll_delay(timestamp, &self.sockets)
	}

	pub(crate) fn get_mut_socket<T: AnySocket<'a>>(&mut self, handle: SocketHandle) -> &mut T {
		self.sockets.get_mut(handle)
	}

	#[cfg(feature = "tcp")]
	pub(crate) fn get_socket_and_context<T: AnySocket<'a>>(
		&mut self,
		handle: SocketHandle,
	) -> (&mut T, &mut smoltcp::iface::Context) {
		(self.sockets.get_mut(handle), self.iface.context())
	}

	/// Closes a TCP socket that the application no longer uses.
	///
	/// The socket stays in the socket set until the connection is shut down, so
	/// that the remaining data and the FIN are still sent. The caller does not
	/// wait for this.
	#[cfg(feature = "tcp")]
	pub(crate) fn close_tcp_handle(&mut self, handle: Handle) {
		let socket = self.sockets.get_mut::<tcp::Socket<'_>>(handle);
		socket.close();
		if socket.is_active() {
			self.closing_tcp_handles.push(handle);
		} else {
			self.sockets.remove(handle);
		}
	}

	#[cfg(feature = "udp")]
	pub(crate) fn destroy_socket(&mut self, handle: Handle) {
		// This deallocates the socket's buffers
		self.sockets.remove(handle);
	}

	#[cfg(feature = "dns")]
	pub(crate) fn start_query(
		&mut self,
		name: &str,
		query_type: DnsQueryType,
	) -> io::Result<QueryHandle> {
		let dns_handle = self.dns_handle.ok_or(Errno::Inval)?;
		let socket: &mut dns::Socket<'a> = self.sockets.get_mut(dns_handle);
		socket
			.start_query(self.iface.context(), name, query_type)
			.map_err(|_| Errno::Io)
	}

	#[cfg(feature = "dns")]
	pub(crate) fn get_mut_dns_socket(&mut self) -> io::Result<&mut dns::Socket<'a>> {
		let dns_handle = self.dns_handle.ok_or(Errno::Inval)?;
		Ok(self.sockets.get_mut(dns_handle))
	}

	#[cfg(any(
		all(target_arch = "riscv64", feature = "gem-net", not(feature = "pci")),
		feature = "rtl8139",
		feature = "virtio-net",
	))]
	fn handle_interrupt(&mut self) {
		self.get_inner_device().handle_interrupt();
	}

	#[cfg(all(
		feature = "virtio-net",
		not(feature = "rtl8139"),
		feature = "pci",
		target_arch = "x86_64"
	))]
	fn handle_device_configuration_interrupt(&mut self) {
		self.get_inner_device()
			.handle_device_configuration_interrupt();
	}

	pub(crate) fn set_polling_mode(&mut self, value: bool) {
		self.get_inner_device().set_polling_mode(value);
	}

	/// Gets the device inside the [smoltcp::phy::Tracer] and [smoltcp::phy::PcapWriter] layers.
	fn get_inner_device(&mut self) -> &mut NetworkDevice {
		let device = &mut self.device;
		#[cfg(feature = "net-trace")]
		let device = device.get_mut();
		#[cfg(feature = "write-pcap-file")]
		let device = device.get_mut();

		device
	}
}

#[cfg(all(test, not(target_os = "none"), feature = "dhcpv4"))]
mod dhcp_tests {
	use smoltcp::iface::{Config, Interface};
	use smoltcp::phy::{Loopback, Medium};
	use smoltcp::wire::EthernetAddress;

	use super::*;

	fn interface() -> Interface {
		let mut device = Loopback::new(Medium::Ethernet);
		let config = Config::new(EthernetAddress([2, 0, 0, 0, 0, 1]).into());
		Interface::new(config, &mut device, Instant::ZERO)
	}

	#[test]
	fn lease_changes_preserve_static_configuration() {
		let mut iface = interface();
		let v6: IpCidr = "2001:db8::2/64".parse().unwrap();
		let v4: IpCidr = "192.0.2.2/24".parse().unwrap();
		iface.update_ip_addrs(|addrs| {
			addrs.push(v6).unwrap();
			addrs.push(v4).unwrap();
		});
		iface
			.routes_mut()
			.add_default_ipv4_route(Ipv4Address::new(192, 0, 2, 1))
			.unwrap();
		let old = iface.routes().get_default_ipv4_route().unwrap().via_router;

		for octet in [10, 11] {
			let ip = Ipv4Cidr::new(Ipv4Address::new(198, 51, 100, octet), 24);
			let router = Ipv4Address::new(198, 51, 100, 1);
			let lease = DhcpLease::install(&mut iface, ip, Some(router)).unwrap();
			assert_eq!(iface.ip_addrs(), &[v6, v4, IpCidr::Ipv4(ip)]);
			assert_eq!(
				iface.routes().get_default_ipv4_route().unwrap().via_router,
				router.into()
			);
			lease.clear(&mut iface);
			assert_eq!(iface.ip_addrs(), &[v6, v4]);
			assert_eq!(
				iface.routes().get_default_ipv4_route().unwrap().via_router,
				old
			);
		}

		let duplicate = Ipv4Cidr::new(Ipv4Address::new(192, 0, 2, 2), 24);
		let lease = DhcpLease::install(&mut iface, duplicate, None).unwrap();
		assert_eq!(iface.ip_addrs(), &[v6, v4]);
		lease.clear(&mut iface);
		assert_eq!(iface.ip_addrs(), &[v6, v4]);
	}

	#[test]
	fn full_address_list_does_not_install_a_dhcp_route() {
		let mut iface = interface();
		iface.update_ip_addrs(|addrs| {
			for last in 1..=addrs.capacity() {
				let ip = Ipv4Address::new(192, 0, 2, u8::try_from(last).unwrap());
				addrs.push(IpCidr::Ipv4(Ipv4Cidr::new(ip, 24))).unwrap();
			}
		});
		let before = iface.ip_addrs().to_vec();
		let lease = Ipv4Cidr::new(Ipv4Address::new(198, 51, 100, 2), 24);
		let router = Ipv4Address::new(198, 51, 100, 1);
		assert!(DhcpLease::install(&mut iface, lease, Some(router)).is_none());
		assert_eq!(iface.ip_addrs(), before);
		assert!(iface.routes().get_default_ipv4_route().is_none());
	}

	#[cfg(feature = "dns")]
	#[test]
	fn configured_dns_precedes_lease_dns_and_skips_duplicates() {
		let first = Ipv4Address::new(192, 0, 2, 1);
		let second = Ipv4Address::new(192, 0, 2, 2);
		let mut servers = vec![IpAddress::Ipv4(first)];
		append_lease_dns(&mut servers, &[first, second, second]);
		assert_eq!(servers, [IpAddress::Ipv4(first), IpAddress::Ipv4(second)]);
	}
}
