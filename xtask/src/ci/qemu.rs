use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpStream, UdpSocket};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::str::from_utf8;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use std::{env, fs, io, thread};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, ValueEnum};
use sysinfo::{CpuRefreshKind, System};
use vsock::{VsockListener, VsockStream};
use wait_timeout::ChildExt as _;
use xshell::cmd;

use crate::arch::Arch;
use crate::ci;
use crate::loader::Target as LoaderTarget;

const DEFAULT_GUEST_IPV4: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 5, 3));
const DEFAULT_GUEST_IPV6: IpAddr =
	IpAddr::V6(Ipv6Addr::new(0xfdfb, 0x5494, 0x2d56, 0, 0, 0, 0, 0x3));
const DEFAULT_GUEST_IPV4_PREFIX_LEN: u8 = 24;
const DEFAULT_GUEST_IPV6_PREFIX_LEN: u8 = 48;
const DEFAULT_GUEST_IPV4_GATEWAY: IpAddr = IpAddr::V4(Ipv4Addr::new(10, 0, 5, 1));
const DEFAULT_GUEST_IPV6_GATEWAY: IpAddr =
	IpAddr::V6(Ipv6Addr::new(0xfdfb, 0x5494, 0x2d56, 0, 0, 0, 0, 0x1));
const DEFAULT_GUEST_IPV4_DNS0: IpAddr = IpAddr::V4(Ipv4Addr::new(9, 9, 9, 9));
const DEFAULT_GUEST_IPV4_DNS1: IpAddr = IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1));
const DEFAULT_GUEST_IPV6_DNS0: IpAddr =
	IpAddr::V6(Ipv6Addr::new(0x2620, 0xfe, 0, 0, 0, 0, 0, 0xfe));
const DEFAULT_GUEST_IPV6_DNS1: IpAddr =
	IpAddr::V6(Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111));

/// Run image on QEMU.
#[derive(Args)]
pub struct Qemu {
	/// Enable hardware acceleration.
	#[arg(long)]
	accel: bool,

	/// Run QEMU using `sudo`.
	#[arg(long)]
	sudo: bool,

	/// Enable PCIe support.
	#[arg(long)]
	pci_e: bool,

	/// Enable UEFI.
	#[arg(long)]
	uefi: bool,

	/// Devices to enable.
	#[arg(long)]
	devices: Vec<Device>,

	/// Do not activate additional virtio features.
	#[arg(long)]
	no_default_virtio_features: bool,

	/// Use a TAP device for networking.
	#[arg(long)]
	tap: bool,

	/// Arguments to pass to QEMU and Hermit, separated by another `--`.
	#[arg(last = true)]
	qemu_and_hermit_args: Vec<String>,
}

#[derive(ValueEnum, PartialEq, Eq, Clone, Copy)]
pub enum Device {
	/// Cadence Gigabit Ethernet MAC (GEM).
	CadenceGem,

	/// RTL8139.
	Rtl8139,

	/// virtio-console via MMIO.
	VirtioConsoleMmio,

	/// virtio-console via PCI.
	VirtioConsolePci,

	/// virtio-fs via MMIO.
	///
	/// This option also starts the `virtiofsd` virtio-fs vhost-user device daemon.
	VirtioFsMmio,

	/// virtio-fs via PCI.
	///
	/// This option also starts the `virtiofsd` virtio-fs vhost-user device daemon.
	VirtioFsPci,

	/// virtio-net via MMIO.
	VirtioNetMmio,

	/// virtio-net via PCI.
	VirtioNetPci,

	/// virtio-rng via MMIO.
	VirtioRngMmio,

	/// virtio-rng via PCI.
	VirtioRngPci,

	/// virtio-vsock via MMIO.
	VirtioVsockMmio,

	/// virtio-vsock via PCI.
	VirtioVsockPci,
}

impl Device {
	fn is_mmio(&self) -> bool {
		matches!(
			self,
			Self::VirtioConsoleMmio
				| Self::VirtioFsMmio
				| Self::VirtioNetMmio
				| Self::VirtioRngMmio
				| Self::VirtioVsockMmio
		)
	}
}

impl Qemu {
	pub fn run(
		self,
		image: &Path,
		features: &[String],
		smp: usize,
		arch: Arch,
		small: bool,
	) -> Result<()> {
		let sh = crate::sh()?;

		let (qemu_args, hermit_args) = ci::split_args(&self.qemu_and_hermit_args);

		let virtiofsd = self
			.devices
			.iter()
			.any(|device| matches!(device, Device::VirtioFsMmio | Device::VirtioFsPci))
			.then(spawn_virtiofsd)
			.transpose()?;
		thread::sleep(Duration::from_millis(100));

		let image_name = image.file_name().unwrap().to_str().unwrap();
		if image_name.contains("rftrace") {
			sh.create_dir("shared/tracedir")?;
		}

		let qemu = env::var("QEMU").unwrap_or_else(|_| format!("qemu-system-{}", arch.qemu()));
		let program = if self.sudo { "sudo" } else { qemu.as_str() };
		let arg = self.sudo.then_some(qemu.as_str());
		let memory = self.memory(image_name, arch, small);

		// CadenceGem requires sifive_u, which in turn requires an SMP of at least 2.
		let effective_smp = if self.devices.contains(&Device::CadenceGem) {
			usize::max(smp, 2)
		} else {
			smp
		};

		let qemu = cmd!(sh, "{program} {arg...}")
			.args(["-display", "none"])
			.args(self.serial_args())
			.args(self.image_args(image, arch)?)
			.args(self.machine_args(arch))
			.args(self.cpu_args(arch))
			.args(["-smp", &effective_smp.to_string()])
			.args(["-m".to_owned(), format!("{memory}M")])
			.args(["-global", "virtio-mmio.force-legacy=off"])
			.args(self.device_args(memory))
			.args(qemu_args)
			.args(self.cmdline_args(image_name, hermit_args, arch));

		eprintln!("$ {qemu}");
		let mut qemu = Command::from(qemu);

		if image_name == "stdin" {
			qemu.stdin(Stdio::piped()).stdout(Stdio::piped());
		}

		let qemu = qemu.spawn().context("Failed to spawn QEMU")?;
		let mut qemu = TerminateChildOnDrop(qemu);

		thread::sleep(Duration::from_millis(100));
		if let Some(status) = qemu.0.try_wait()? {
			ensure!(
				self.qemu_success(status, arch),
				"QEMU exit code: {:?}",
				status.code()
			);
		}

		let guest_ip = self.guest_ip();

		match image_name {
			"axum-example" | "http_server" | "http_server_poll" | "http_server_select" => {
				test_http_server(guest_ip)?;
			}
			"httpd" => test_httpd(guest_ip)?,
			"testudp" => test_testudp(guest_ip)?,
			"miotcp" => test_miotcp(guest_ip)?,
			"mioudp" => test_mioudp(guest_ip)?,
			"poll" => test_poll(guest_ip)?,
			"stdin" => test_stdin(&mut qemu.0)?,
			"vsock" => {
				let has_client = features
					.iter()
					.flat_map(|s| s.split(&[' ', ','][..]))
					.any(|feature| feature == "client");
				if has_client {
					test_vsock_client()?;
				} else {
					test_vsock_server()?;
				}
			}
			_ => {}
		}

		if matches!(
			image_name,
			"axum-example" | "http_server" | "http_server_poll" | "http_server_select" | "vsock"
		) || self.devices.contains(&Device::CadenceGem)
		// sifive_u, on which we test CadenceGem, does not support software shutdowns, so we have to terminate the machine ourselves.
		{
			qemu.0.terminate()?;
		}

		let status = qemu.0.wait_timeout(Duration::from_secs(60 * 6))?;
		let Some(status) = status else {
			bail!("QEMU timeout")
		};
		ensure!(
			self.qemu_success(status, arch),
			"QEMU exit code: {:?}",
			status.code()
		);

		if let Some(mut virtiofsd) = virtiofsd {
			let status = virtiofsd.0.wait()?;
			assert!(status.success());
		}

		if image_name.contains("rftrace") {
			check_rftrace(image)?;
		}

		Ok(())
	}

	fn image_args(&self, image: &Path, arch: Arch) -> Result<Vec<String>> {
		let loader = crate::loader::build_for_ci(self.loader_target(arch))?;
		let loader = loader.to_str().unwrap().to_owned();

		let image_args = if self.uefi {
			let sh = crate::sh()?;
			sh.remove_path("target/esp")?;

			// Spec: https://uefi.org/specs/UEFI/2.11/03_Boot_Manager.html#removable-media-boot-behavior
			// EDK II: https://github.com/tianocore/edk2/blob/edk2-stable202511/MdePkg/Include/Uefi/UefiSpec.h#L2264-L2273
			sh.create_dir("target/esp/EFI/BOOT")?;
			sh.copy_file(loader, "target/esp/EFI/BOOT/BOOTX64.EFI")?;
			sh.copy_file(image, "target/esp/EFI/BOOT/hermit-app")?;

			use ovmf_prebuilt::{Arch, FileType, Prebuilt, Source};

			let prebuilt =
				Prebuilt::fetch(Source::LATEST, "target/ovmf").expect("failed to update prebuilt");
			let code = prebuilt.get_file(Arch::X64, FileType::Code);
			let vars = prebuilt.get_file(Arch::X64, FileType::Vars);

			vec![
				"-drive".to_owned(),
				format!("if=pflash,format=raw,readonly=on,file={}", code.display()),
				"-drive".to_owned(),
				format!("if=pflash,format=raw,readonly=on,file={}", vars.display()),
				"-drive".to_owned(),
				"format=raw,file=fat:rw:target/esp".to_owned(),
			]
		} else {
			let mut image_args = vec!["-kernel".to_owned(), loader];
			match arch {
				Arch::X86_64 | Arch::Riscv64 => {
					image_args.push("-initrd".to_owned());
					image_args.push(image.to_str().unwrap().to_owned());
				}
				Arch::Aarch64 | Arch::Aarch64Be => {
					image_args.push("-device".to_owned());
					image_args.push(format!(
						"guest-loader,addr=0x48000000,initrd={}",
						image.display()
					));
				}
			}
			image_args
		};

		Ok(image_args)
	}

	fn loader_target(&self, arch: Arch) -> LoaderTarget {
		match arch {
			Arch::X86_64 if self.uefi => LoaderTarget::X86_64Uefi,
			Arch::X86_64 => LoaderTarget::X86_64Multiboot,
			Arch::Aarch64 => LoaderTarget::Aarch64Elf,
			Arch::Aarch64Be => LoaderTarget::Aarch64BeElf,
			Arch::Riscv64 => LoaderTarget::Riscv64Sbi,
		}
	}

	fn is_mmio(&self) -> bool {
		self.devices.iter().any(Device::is_mmio)
	}

	fn machine_args(&self, arch: Arch) -> Vec<String> {
		if arch == Arch::X86_64 && self.is_mmio() {
			vec![
				"-M".to_owned(),
				"microvm,x-option-roms=off,pit=off,pic=off,rtc=on,auto-kernel-cmdline=off,acpi=off"
					.to_owned(),
				"-global".to_owned(),
				"virtio-mmio.force-legacy=off".to_owned(),
				"-nodefaults".to_owned(),
				"-no-user-config".to_owned(),
			]
		} else if self.pci_e {
			vec!["-machine".to_owned(), "q35".to_owned()]
		} else if arch == Arch::Aarch64 || arch == Arch::Aarch64Be {
			vec!["-machine".to_owned(), "virt,gic-version=3".to_owned()]
		} else if arch == Arch::Riscv64 {
			// CadenceGem requires sifive_u
			let machine = if self.devices.contains(&Device::CadenceGem) {
				"sifive_u"
			} else {
				"virt"
			};

			let opensbi_paths = &[
				"opensbi/generic/firmware/fw_jump.bin", // Local
				"/usr/lib/riscv64-linux-gnu/opensbi/generic/fw_jump.bin", // Ubuntu
				"/usr/share/opensbi/generic/firmware/fw_jump.bin", // Alpine
				"/usr/share/opensbi/lp64/generic/firmware/fw_jump.bin", // Arch
			];
			let opensbi_path = opensbi_paths
				.iter()
				.copied()
				.find(|p| fs::exists(p).unwrap_or_default())
				.expect("OpenSBI was not found");

			vec![
				"-machine".to_owned(),
				machine.to_owned(),
				"-bios".to_owned(),
				opensbi_path.to_owned(),
			]
		} else {
			vec![]
		}
	}

	fn cpu_args(&self, arch: Arch) -> Vec<String> {
		let mut cpu_args = vec![];

		if self.accel {
			cfg_select! {
				target_os = "linux" => {
					cpu_args.push("-accel".to_owned());
					cpu_args.push("kvm".to_owned());
					cpu_args.push("-cpu".to_owned());
					cpu_args.push("host".to_owned());
				}
				target_os = "macos" => {
					cpu_args.push("-accel".to_owned());
					cpu_args.push("hvf".to_owned());
					cpu_args.push("-cpu".to_owned());
					cpu_args.push("host".to_owned());
				}
				_ => {
					todo!();
				}
			}
		}

		match arch {
			Arch::X86_64 => {
				if !self.accel {
					cpu_args.push("-cpu".to_owned());
					cpu_args.push("Skylake-Client".to_owned());
				}

				cpu_args.push("-device".to_owned());
				cpu_args.push("isa-debug-exit,iobase=0xf4,iosize=0x04".to_owned());
				cpu_args
			}
			Arch::Aarch64 | Arch::Aarch64Be => {
				if !self.accel {
					cpu_args.push("-cpu".to_owned());
					cpu_args.push("max,lpa2=off".to_owned());
				}

				cpu_args.push("-semihosting".to_owned());
				cpu_args
			}
			Arch::Riscv64 => {
				if !self.accel {
					// CadenceGem does not seem to work with rv64 as the CPU,
					// possibly because it requires sifive_u as the machine.
					if !self.devices.contains(&Device::CadenceGem) {
						cpu_args.push("-cpu".to_owned());
						cpu_args.push("rv64".to_owned());
					}
				}

				cpu_args.push("-semihosting".to_owned());
				cpu_args
			}
		}
	}

	fn memory(&self, image_name: &str, arch: Arch, small: bool) -> usize {
		if small && image_name == "hello_world" {
			return match arch {
				Arch::X86_64 => {
					if self.uefi {
						64
					} else {
						32
					}
				}
				Arch::Aarch64 | Arch::Aarch64Be => 144,
				Arch::Riscv64 => 86,
			};
		}

		1024
	}

	fn serial_args(&self) -> &[&str] {
		if self
			.devices
			.iter()
			.any(|device| matches!(device, Device::VirtioConsoleMmio | Device::VirtioConsolePci))
		{
			&[]
		} else {
			&["-serial", "stdio"]
		}
	}

	fn device_args(&self, memory: usize) -> Vec<String> {
		let netdev_options = if self.tap {
			"tap,id=net0,script=xtask/hermit-ifup,vhost=on"
		} else {
			"user,id=net0,hostfwd=tcp::9975-:9975,hostfwd=udp::9975-:9975,net=192.168.76.0/24,dhcpstart=192.168.76.9"
		};

		self.devices
			.iter()
			.copied()
			.flat_map(|device| match device {
				Device::CadenceGem => {
					vec![
						"-nic".to_owned(),
						format!("{netdev_options},model=cadence_gem"),
					]
				}
				device @ (Device::Rtl8139 | Device::VirtioNetMmio | Device::VirtioNetPci) => {
					let mut netdev_args = vec![
						"-netdev".to_owned(),
						netdev_options.to_owned(),
						"-device".to_owned(),
					];

					let mut device_arg = match device {
						Device::VirtioNetPci => "virtio-net-pci,netdev=net0,disable-legacy=on",
						Device::VirtioNetMmio => "virtio-net-device,netdev=net0",
						Device::Rtl8139 => "rtl8139,netdev=net0",
						_ => unreachable!(),
					}
					.to_owned();

					if !self.no_default_virtio_features
						&& (device == Device::VirtioNetPci || device == Device::VirtioNetMmio)
					{
						device_arg.push_str(",packed=on,mq=on");
					}

					netdev_args.push(device_arg);

					netdev_args
				}
				device @ (Device::VirtioFsMmio | Device::VirtioFsPci) => {
					let device_arg = match device {
						Device::VirtioFsMmio => "vhost-user-fs-device",
						Device::VirtioFsPci => "vhost-user-fs-pci",
						_ => unreachable!(),
					};
					let default_virtio_features = if self.no_default_virtio_features {
						""
					} else {
						",packed=on"
					};
					vec![
						"-chardev".to_owned(),
						"socket,id=char0,path=./vhostqemu".to_owned(),
						"-device".to_owned(),
						format!(
							"{device_arg},queue-size=1024{default_virtio_features},chardev=char0,tag=root"
						),
						"-object".to_owned(),
						format!(
							"memory-backend-file,id=mem,size={memory}M,mem-path=/dev/shm,share=on"
						),
						"-numa".to_owned(),
						"node,memdev=mem".to_owned(),
					]
				}
				device @ (Device::VirtioConsoleMmio | Device::VirtioConsolePci) => {
					let device_arg = match device {
						Device::VirtioConsoleMmio => "virtio-serial-device",
						Device::VirtioConsolePci => "virtio-serial-pci,disable-legacy=on",
						_ => unreachable!(),
					};

					vec![
						"-chardev".to_owned(),
						"stdio,id=char0,mux=on".to_owned(),
						"-serial".to_owned(),
						"chardev:char0".to_owned(),
						"-device".to_owned(),
						device_arg.to_owned(),
						"-device".to_owned(),
						"virtconsole,chardev=char0".to_owned(),
					]
				}
				device @ (Device::VirtioRngMmio | Device::VirtioRngPci) => {
					let device_arg = match device {
						Device::VirtioRngMmio => "virtio-rng-device",
						Device::VirtioRngPci => "virtio-rng-pci,disable-legacy=on",
						_ => unreachable!(),
					};

					vec!["-device".to_owned(), device_arg.to_owned()]
				}
				device @ (Device::VirtioVsockMmio | Device::VirtioVsockPci) => {
					let device_arg = match device {
						Device::VirtioVsockMmio => "vhost-vsock-device",
						Device::VirtioVsockPci => "vhost-vsock-pci,disable-legacy=on",
						_ => unreachable!(),
					};
					let device_arg = format!("{device_arg},guest-cid=3");

					vec!["-device".to_owned(), device_arg]
				}
			})
			.collect()
	}

	fn cmdline_args(&self, image_name: &str, hermit_args: &[String], arch: Arch) -> Vec<String> {
		let (user_kernel_args, user_app_args) = ci::split_args(hermit_args);

		let mut cmdline = self.kernel_args(arch);
		cmdline.extend(user_kernel_args.iter().cloned());

		let mut app_args = self.app_args(image_name);
		app_args.extend(user_app_args.iter().cloned());
		if !app_args.is_empty() {
			cmdline.push("--".to_owned());
			cmdline.append(&mut app_args);
		}

		if cmdline.is_empty() {
			return vec![];
		}

		vec!["-append".to_owned(), cmdline.join(" ")]
	}

	fn kernel_args(&self, arch: Arch) -> Vec<String> {
		let mut args = vec![];
		if arch == Arch::X86_64 && self.is_mmio() {
			let frequency = get_frequency();
			args.extend(["-freq".to_owned(), frequency.to_string()]);
		}
		if self.tap {
			args.push(format!(
				"ip={DEFAULT_GUEST_IPV4}/{DEFAULT_GUEST_IPV4_PREFIX_LEN}:{DEFAULT_GUEST_IPV4_GATEWAY}::::{DEFAULT_GUEST_IPV4_DNS0}:{DEFAULT_GUEST_IPV4_DNS1}"
			));
			args.push(format!(
				"ip=[{DEFAULT_GUEST_IPV6}]/{DEFAULT_GUEST_IPV6_PREFIX_LEN}:[{DEFAULT_GUEST_IPV6_GATEWAY}]::::[{DEFAULT_GUEST_IPV6_DNS0}]:[{DEFAULT_GUEST_IPV6_DNS1}]"
			));
		}
		args
	}

	fn app_args(&self, image_name: &str) -> Vec<String> {
		match image_name {
			"hermit-wasm" => vec!["/root/hello_world.wasm".to_owned()],
			_ => vec![],
		}
	}

	fn qemu_success(&self, status: ExitStatus, arch: Arch) -> bool {
		if status.code().is_none() {
			return true;
		}

		if arch == Arch::X86_64 {
			status.success() || status.code() == Some(3)
		} else {
			status.success()
		}
	}

	fn guest_ip(&self) -> IpAddr {
		// FIXME: We want to also test IPv6, but the current test setup is not really
		// suitable for dual-stack
		if self.tap {
			DEFAULT_GUEST_IPV4
		} else {
			Ipv4Addr::LOCALHOST.into()
		}
	}
}

fn spawn_virtiofsd() -> Result<TerminateChildOnDrop> {
	let sh = crate::sh()?;

	sh.create_dir("shared")?;

	let cmd = cmd!(
		sh,
		"virtiofsd --socket-path=./vhostqemu --shared-dir ./shared --announce-submounts --sandbox none --seccomp none --inode-file-handles=never"
	);

	eprintln!("$ {cmd}");

	let virtiofsd = Command::from(cmd).spawn()?;
	let virtiofsd = TerminateChildOnDrop(virtiofsd);
	Ok(virtiofsd)
}

fn get_frequency() -> u64 {
	let mut sys = System::new();
	sys.refresh_cpu_specifics(CpuRefreshKind::nothing().with_frequency());
	let frequency = sys.cpus().first().unwrap().frequency();
	if !sys.cpus().iter().all(|cpu| cpu.frequency() == frequency) {
		eprintln!("CPU frequencies are not all equal");
	}
	frequency
}

fn test_stdin(child: &mut Child) -> Result<()> {
	/// Upper bound for the guest to echo back every message. This only
	/// caps the failure case — the test stops waiting as soon as the last
	/// message shows up.
	const ECHO_TIMEOUT: Duration = Duration::from_secs(60);

	thread::sleep(Duration::from_secs(10));
	let messages = ["Hello, there!", "Hello, again!", "Bye-bye!"];

	// Reading blocks, so the echo is collected on a separate thread while
	// the main thread feeds stdin.
	let stdout = child.stdout.take().unwrap();
	let (tx, rx) = mpsc::channel();
	thread::spawn(move || {
		for line in BufReader::new(stdout).lines() {
			let Ok(line) = line else { break };
			if tx.send(line).is_err() {
				break;
			}
		}
	});

	let mut stdin = child.stdin.take().unwrap();
	for message in messages {
		writeln!(&mut stdin, "{message}")?;
		stdin.flush()?;
		thread::sleep(Duration::from_secs(1));
	}

	// Wait for the guest to echo everything back before terminating QEMU.
	// Terminating after a fixed delay cut the output off mid-line on slow
	// targets, such as aarch64_be, which is emulated without hardware
	// acceleration.
	let mut stdout_lines = Vec::new();
	let mut missing = messages.to_vec();
	let deadline = Instant::now() + ECHO_TIMEOUT;
	while !missing.is_empty() {
		let Some(timeout) = deadline.checked_duration_since(Instant::now()) else {
			break;
		};
		let Ok(line) = rx.recv_timeout(timeout) else {
			break;
		};
		missing.retain(|message| !line.contains(message));
		stdout_lines.push(line);
	}

	child.terminate()?;

	for line in &stdout_lines {
		println!("{line}");
	}

	assert!(missing.is_empty(), "missing from output: {missing:?}");

	Ok(())
}

fn test_vsock_connection(mut stream: VsockStream) -> Result<()> {
	let messages = ["Hello, there!", "Hello, again!", "Bye-bye!"];
	for message in messages {
		writeln!(&mut stream, "{message}")?;
		thread::sleep(Duration::from_secs(1));
	}

	const BUF_SIZE: usize = 8 * 1024;
	let mut buf = vec![0; BUF_SIZE];
	let n = stream.read(&mut buf)?;
	let s = str::from_utf8(&buf[0..n])?;
	let received_messages = s.trim().split('\n').collect::<Vec<_>>();
	assert_eq!(received_messages, messages);

	Ok(())
}

fn test_vsock_client() -> Result<()> {
	let listener = VsockListener::bind_with_cid_port(vsock::VMADDR_CID_ANY, 9975)?;
	let (stream, _addr) = listener.accept()?;

	test_vsock_connection(stream)?;

	let dur = Duration::from_secs(10);
	eprintln!("[CI] Sleeping {dur:?} to free up VSOCK port again.");
	thread::sleep(dur);

	Ok(())
}

fn test_vsock_server() -> Result<()> {
	thread::sleep(Duration::from_secs(10));

	for i in 0usize..10 {
		eprintln!("[CI] Opening connection {i}...");
		let stream = VsockStream::connect_with_cid_port(3, 9975)?;

		test_vsock_connection(stream)?;
		thread::sleep(Duration::from_secs(1));
	}

	Ok(())
}

fn test_http_server(guest_ip: IpAddr) -> Result<()> {
	thread::sleep(Duration::from_secs(10));
	let url = if guest_ip.is_ipv4() {
		format!("http://{guest_ip}:9975")
	} else {
		format!("http://[{guest_ip}]:9975")
	};
	eprintln!("[CI] GET {url}");
	let body = ureq::get(url)
		.config()
		.timeout_global(Some(Duration::from_secs(3)))
		.build()
		.call()?
		.into_body()
		.read_to_string()?;
	eprintln!("[CI] body = {body:?}");
	assert_eq!(body, "Hello, world!\n");
	Ok(())
}

fn test_httpd(guest_ip: IpAddr) -> Result<()> {
	thread::sleep(Duration::from_secs(10));
	let socket_addr = SocketAddr::new(guest_ip, 9975);
	eprintln!("[CI] GET / via TCP to {socket_addr}, then shut down writing");
	let mut stream = TcpStream::connect(socket_addr)?;
	stream.set_read_timeout(Some(Duration::from_secs(3)))?;
	stream.write_all(b"GET / HTTP/1.0\r\n\r\n")?;
	stream.shutdown(Shutdown::Write)?;
	let mut response = String::new();
	stream.read_to_string(&mut response)?;
	eprintln!("[CI] {response}");
	let body = response.split_once("\r\n\r\n").map(|(_, body)| body);
	assert_eq!(
		body.and_then(|body| body.lines().next()),
		Some("Hello from Hermit! 🦀")
	);
	Ok(())
}

fn test_testudp(guest_ip: IpAddr) -> Result<()> {
	thread::sleep(Duration::from_secs(10));
	let buf = "exit";
	let socket_addr = SocketAddr::new(guest_ip, 9975);
	eprintln!("[CI] send {buf:?} via UDP to {socket_addr}");
	let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
	socket.connect(socket_addr)?;
	socket.send(buf.as_bytes())?;

	Ok(())
}

fn test_miotcp(guest_ip: IpAddr) -> Result<()> {
	thread::sleep(Duration::from_secs(10));
	let buf = "exit";
	let socket_addr = SocketAddr::new(guest_ip, 9975);
	eprintln!("[CI] send {buf:?} via TCP to {socket_addr}");
	let mut stream = TcpStream::connect(socket_addr)?;
	stream.write_all(buf.as_bytes())?;

	let mut buf = vec![];
	let received = stream.read_to_end(&mut buf)?;
	eprintln!("[CI] receive: {}", from_utf8(&buf[..received])?);

	Ok(())
}

fn test_poll(guest_ip: IpAddr) -> Result<()> {
	thread::sleep(Duration::from_secs(10));
	let buf = "exit";
	let socket_addr = SocketAddr::new(guest_ip, 9975);
	eprintln!("[CI] send {buf:?} via TCP to {socket_addr}");
	let mut stream = TcpStream::connect(socket_addr)?;
	stream.write_all(buf.as_bytes())?;

	let mut buf = vec![];
	let received = stream.read_to_end(&mut buf)?;
	eprintln!("[CI] receive: {}", from_utf8(&buf[..received])?);

	Ok(())
}

fn test_mioudp(guest_ip: IpAddr) -> Result<()> {
	thread::sleep(Duration::from_secs(10));
	let buf = "exit";
	let socket_addr = SocketAddr::new(guest_ip, 9975);
	eprintln!("[CI] send {buf:?} via UDP to {socket_addr}");
	let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
	socket.connect(socket_addr)?;
	socket.send(buf.as_bytes())?;

	socket.set_read_timeout(Some(Duration::from_secs(10)))?;
	let mut buf = [0; 128];
	let received = socket.recv(&mut buf)?;
	eprintln!("[CI] receive: {}", from_utf8(&buf[..received])?);

	Ok(())
}

fn check_rftrace(image: &Path) -> Result<()> {
	let sh = crate::sh()?;
	let image_name = image.file_name().unwrap().to_str().unwrap();

	let llvm_nm = crate::binutil("llvm-nm");
	let symbols = cmd!(sh, "{llvm_nm} --demangle --numeric-sort {image}")
		.output()?
		.stdout;
	sh.write_file(format!("shared/tracedir/{image_name}.sym"), symbols)?;

	let replay = cmd!(
		sh,
		"uftrace replay --data=shared/tracedir --output-fields=tid"
	)
	.read()?;
	eprintln!("[CI] replay: {replay}");

	let expected = fs::read_to_string("xtask/src/ci/rftrace.snap")?;
	if !replay.starts_with(&expected) {
		eprintln!("[CI] expected: {expected}");
		bail!("rftrace output does not match snapshot");
	}

	eprintln!("[CI] replay matches snapshot");

	Ok(())
}

struct TerminateChildOnDrop(Child);

impl Drop for TerminateChildOnDrop {
	fn drop(&mut self) {
		// We ignore errors here, since the process may already be dead,
		// resulting in `ESRCH`.
		self.0.terminate().ok();
	}
}

trait ChildExt {
	// Migrate to `unix_send_signal` once stable:
	// https://github.com/rust-lang/rust/issues/141975
	fn send_signal(&self, signal: i32) -> io::Result<()>;

	// We are using `SIGTERM` here to allow `sudo` to forward the signal.
	fn terminate(&mut self) -> io::Result<()> {
		self.send_signal(libc::SIGTERM)
	}
}

impl ChildExt for Child {
	fn send_signal(&self, signal: i32) -> io::Result<()> {
		let pid = self.id() as libc::pid_t;

		let ret = unsafe { libc::kill(pid, signal) };
		if ret == -1 {
			return Err(io::Error::last_os_error());
		}

		Ok(())
	}
}
