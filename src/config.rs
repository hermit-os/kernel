pub(crate) const KERNEL_STACK_SIZE: usize = 0x8000;

pub const DEFAULT_STACK_SIZE: usize = 0x0001_0000;

pub(crate) const USER_STACK_SIZE: usize = 0x0008_0000;

#[cfg(feature = "virtio")]
#[allow(dead_code)]
pub(crate) const VIRTIO_MAX_QUEUE_SIZE: u16 = if cfg!(feature = "pci") { 2048 } else { 1024 };

/// Default idle time in seconds before TCP sends keep-alive probes
#[cfg(feature = "tcp")]
pub(crate) const DEFAULT_TCP_KEEPIDLE: u16 = 75;

#[cfg(feature = "virtio-vsock")]
pub(crate) const VSOCK_PACKET_SIZE: u32 = 8192;

#[cfg(feature = "virtio-console")]
pub(crate) const CONSOLE_PACKET_SIZE: u32 = 8192;

#[cfg(feature = "virtio-rng")]
pub(crate) const RNG_PACKET_SIZE: u32 = 32;

/// Default size in bytes of the send and receive buffer of each TCP socket.
#[cfg(feature = "tcp")]
pub(crate) const DEFAULT_TCP_BUFFER_SIZE: usize = 0x40000;
