//! The Hermit kernel.
//!
//! This _library operating system_ (libOS) compiles to a static library
//! (libhermit.a) that applications can link against to create a _Unikernel_.
//!
//! The API documented here does not matter to such an application.
//! Such an application would use it's languages standard library which
//! internally calls this kernel's system call functions ([`syscalls`]).
//!
//! # Using Hermit
//!
//! To run a Rust application with Hermit, see [hermit-rs].
//!
//! To run a C or C++ application with Hermit, see [hermit-c].
//!
//! # Building the kernel manually
//!
//! You can build the kernel with default features for x86-64 like this:
//!
//! ```sh
//! cargo xtask build --arch x86_64
//! ```
//!
//! For more information, run:
//!
//! ```
//! cargo xtask build --help
//! ```
//!
//! # Using an initramfs with Hermit
//!
//! When the `initramfs` feature is enabled, Hermit supports loading an initramfs,
//! which is expected to be an uncompressed [tar file in UStar format](https://en.wikipedia.org/wiki/Tar_(computing)#UStar_format).
//! It is expected to contain a `hermit.toml` file in the archive root,
//! conforming to the format of [`hermit_entry::config::Config`](https://docs.rs/hermit-entry/latest/hermit_entry/config/enum.Config.html).
//!
//! When using [Uhyve], this file should be furthermore compressed using `gzip`,
//! and passed instead of the kernel.
//!
//! The tar file can be created using a command line like:
//! ```shell
//! tar -czv -H ustar f some-image.hermit.gz hermit.toml $inputs
//! ```
//!
//! # Features
//!
#![cfg_attr(
	not(feature = "document-features"),
	doc = "Activate the `document-features` Cargo feature to see feature docs here."
)]
#![cfg_attr(feature = "document-features", doc = document_features::document_features!())]
//!
//! # Compile-time environment variables
//!
//! Compile-time environment variables are read from the build environment.
//!
//! - **`HERMIT_CAREFUL`** — Compiles the kernel with [`cargo careful`].
//!
//! [`cargo careful`]: https://github.com/RalfJung/cargo-careful
//!
//! # Run-time environment variables
//!
//! Run-time environment variables can be set via `env=KEY=VALUE` kernel args.
//!
//! ## Network environment variables
//!
//! - **`HERMIT_MTU`** — Sets the *maximum transmission unit* (MTU). Defaults to `1500`.
//! - **`HERMIT_MRG_RXBUF_SIZE`** — Sets the receive buffer size. Useful for testing receive buffer merging of virtio-net devices when the feature `VIRTIO_NET_F_MRG_RXBUF` is negotiated. Defaults to unset.
//! - **`HERMIT_PCAP_PATH`** — Sets the packet capture file path. Defaults to `/root/`. See the `write-pcap-file` feature for details.
//! - **`HERMIT_TCP_BUFFER_SIZE`** — Sets the size in bytes of the send and receive buffer of each TCP socket. Larger buffers allow more data in flight and a larger TCP window, which increases the throughput, but each socket allocates two buffers of this size. Defaults to `262144` (256 KiB).
//!
//! IP address, gateway and DNS are configured via the `ip=` command-line parameter for the kernel and do not have a default value:
//!
//! - `ip=none` or `ip=off` do not configure a network interface.
//! - `ip=dhcp` uses DHCPv4 for configuring the network interface.
//! - `ip=10.0.5.3/24:10.0.5.1::::1.1.1.1:1.0.0.1` would configure the static IP address `10.0.5.3`, set the gateway as `10.0.5.1` and configure two DNS servers.
//!
//! ## Output environment variables
//!
//! - **`NO_COLOR`** — Prevents the addition of ANSI colors to the kernel output. Defaults to unset. For details, see [`NO_COLOR`].
//! - **`HERMIT_LOG_LEVEL_FILTER`** — Sets the lowest log level to print. Defaults to `info`.
//!
//! [`NO_COLOR`]: https://no-color.org/
//!
//! ## Deprecated environment variables
//!
//! - **`UHYVE_MOUNT`** — Sets the Uhyve mount point. Defaults to `/root`. Nowadays Uhyve supplies this to the kernel.
//!
//! [hermit-rs]: https://github.com/hermit-os/hermit-rs
//! [hermit-c]: https://github.com/hermit-os/hermit-c
//! [Uhyve]: https://github.com/hermit-os/uhyve

#![allow(clippy::missing_safety_doc)]
#![cfg_attr(
	any(target_arch = "aarch64", target_arch = "riscv64"),
	allow(incomplete_features)
)]
#![cfg_attr(target_arch = "x86_64", feature(abi_x86_interrupt))]
#![cfg_attr(
	any(
		feature = "virtio",
		feature = "rtl8139",
		feature = "tcp",
		feature = "udp"
	),
	feature(allocator_ext)
)]
#![cfg_attr(docsrs, feature(doc_cfg))]
#![cfg_attr(not(any(feature = "common-os", feature = "nostd")), feature(linkage))]
#![cfg_attr(
	any(target_arch = "aarch64", target_arch = "riscv64"),
	feature(specialization)
)]
#![cfg_attr(
	not(any(feature = "common-os", feature = "nostd")),
	feature(thread_local)
)]
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", feature(custom_test_frameworks))]
#![cfg_attr(all(target_os = "none", test), test_runner(crate::rt::test_runner))]
#![cfg_attr(
	all(target_os = "none", test),
	reexport_test_harness_main = "test_main"
)]
#![cfg_attr(all(target_os = "none", test), no_main)]
// FIXME: move this to `Cargo.toml` once stable
#![feature(strict_provenance_lints)]
#![warn(implicit_provenance_casts)]

// EXTERNAL CRATES
#[macro_use]
extern crate alloc;
#[macro_use]
extern crate bitflags;
#[macro_use]
extern crate log;
#[cfg(not(target_os = "none"))]
#[macro_use]
extern crate std;

#[macro_use]
mod macros;

#[macro_use]
mod logging;

#[cfg(feature = "acpi")]
mod acpi;
pub mod arch;
#[cfg(all(feature = "common-os", target_arch = "x86_64"))]
pub mod common_os;
pub mod config;
pub mod console;
mod drivers;
mod entropy;
mod env;
pub mod errno;
mod executor;
pub mod fd;
pub mod fs;
mod init_buf;
mod init_cell;
pub mod io;
pub mod mm;
#[cfg(target_os = "none")]
pub mod rt;
pub mod scheduler;
#[cfg(feature = "shell")]
mod shell;
mod synch;
pub mod syscalls;
pub mod time;
#[cfg(feature = "uhyve")]
mod uhyve;

pub(crate) mod built_info {
	include!(concat!(env!("OUT_DIR"), "/built.rs"));
}
