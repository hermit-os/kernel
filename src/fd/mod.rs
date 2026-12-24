use alloc::sync::Arc;
#[cfg(any(feature = "net", feature = "virtio-vsock"))]
use core::ffi::c_int;
use core::future;
use core::mem::MaybeUninit;
use core::pin::pin;
use core::task::Poll::{Pending, Ready};
use core::time::Duration;

use bitfield_struct::bitfield;
use num_enum::{IntoPrimitive, TryFromPrimitive};
#[cfg(feature = "net")]
use smoltcp::wire::{IpEndpoint, IpListenEndpoint};
#[cfg(any(feature = "net", feature = "virtio-vsock"))]
use zerocopy::{FromBytes, native_endian};

pub(crate) use self::delegate::Fd;
use crate::arch::kernel::core_local::core_scheduler;
use crate::errno::Errno;
use crate::executor::block_on;
use crate::fs::{FileAttr, SeekWhence};
use crate::io;
use crate::syscalls::DirentFormat;
#[cfg(any(feature = "net", feature = "virtio-vsock"))]
use crate::syscalls::socket::{Ipproto, SOL_SOCKET, socklen_t};

mod delegate;
mod eventfd;
pub(crate) mod null_file;
pub(crate) mod random_file;
#[cfg(any(feature = "net", feature = "virtio-vsock"))]
pub(crate) mod socket;
pub(crate) mod stdio;

pub(crate) const STDIN_FILENO: RawFd = 0;
pub(crate) const STDOUT_FILENO: RawFd = 1;
pub(crate) const STDERR_FILENO: RawFd = 2;

#[cfg(any(feature = "net", feature = "virtio-vsock"))]
#[derive(Debug)]
pub(crate) enum Endpoint {
	#[cfg(feature = "net")]
	Ip(IpEndpoint),
	#[cfg(feature = "virtio-vsock")]
	Vsock(socket::vsock::VsockEndpoint),
}

#[cfg(any(feature = "net", feature = "virtio-vsock"))]
#[derive(Debug)]
pub(crate) enum ListenEndpoint {
	#[cfg(feature = "net")]
	Ip(IpListenEndpoint),
	#[cfg(feature = "virtio-vsock")]
	Vsock(socket::vsock::VsockListenEndpoint),
}

#[allow(dead_code)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum SocketOption {
	TcpOption(SocketOptionTcp),
	SocketOption(SocketOptionSocket),
}

#[cfg(any(feature = "net", feature = "virtio-vsock"))]
impl SocketOption {
	pub fn from_level_optname(level: i32, optname: i32) -> Option<SocketOption> {
		if level == SOL_SOCKET {
			SocketOptionSocket::try_from(optname)
				.ok()
				.map(SocketOption::SocketOption)
		} else {
			let protocol = u8::try_from(level)
				.ok()
				.and_then(|proto| Ipproto::try_from(proto).ok())?;

			match protocol {
				Ipproto::Tcp => SocketOptionTcp::try_from(optname)
					.ok()
					.map(SocketOption::TcpOption),
				_ => None,
			}
		}
	}
}

#[cfg(any(feature = "net", feature = "virtio-vsock"))]
#[derive(Debug)]
#[repr(transparent)]
pub struct SocketOptionValue<'a>(Option<&'a [u8]>);

#[cfg(any(feature = "net", feature = "virtio-vsock"))]
impl SocketOptionValue<'_> {
	/// Creates a new socket option value from a raw pointer and its size
	///
	/// # Safety
	///
	/// * `optval` must be a null ptr, or a valid pointer provided to a `setsockopt` system call
	/// * `optlen` must be the data length of the `optval` ptr, as provided to a `setsockopt` system
	///   call
	pub unsafe fn new(optval: *const core::ffi::c_void, optlen: socklen_t) -> Self {
		if optlen == 0 || optval.is_null() {
			return Self(None);
		}

		let slice = unsafe { core::slice::from_raw_parts(optval.cast::<u8>(), optlen as usize) };
		Self(Some(slice))
	}
}

#[cfg(any(feature = "net", feature = "virtio-vsock"))]
impl TryFrom<&SocketOptionValue<'_>> for i32 {
	type Error = Errno;

	fn try_from(value: &SocketOptionValue<'_>) -> Result<Self, Self::Error> {
		let Some(value) = value.0 else {
			return Err(Errno::Inval);
		};

		if value.len() != size_of::<i32>() {
			return Err(Errno::Inval);
		}

		let value = native_endian::I32::ref_from_bytes(value).map_err(|_| Errno::Inval)?;

		Ok(value.get())
	}
}

#[cfg(any(feature = "net", feature = "virtio-vsock"))]
impl TryFrom<&SocketOptionValue<'_>> for bool {
	type Error = Errno;

	fn try_from(value: &SocketOptionValue<'_>) -> Result<Self, Self::Error> {
		let value: i32 = value.try_into()?;
		Ok(value != 0)
	}
}

#[derive(TryFromPrimitive, IntoPrimitive, PartialEq, Eq, Clone, Copy, Debug)]
#[repr(i32)]
#[non_exhaustive]
pub(crate) enum SocketOptionTcp {
	#[doc(alias = "TCP_NODELAY")]
	TcpNoDelay = 1,
	#[doc(alias = "TCP_KEEPIDLE")]
	KeepIdle = 4,
	#[doc(alias = "TCP_KEEPINTVL")]
	KeepIntvl = 5,
	#[doc(alias = "TCP_KEEPCNT")]
	KeepCnt = 6,
}

#[derive(TryFromPrimitive, IntoPrimitive, PartialEq, Eq, Clone, Copy, Debug)]
#[repr(i32)]
#[non_exhaustive]
pub(crate) enum SocketOptionSocket {
	#[doc(alias = "SO_REUSEADDR")]
	ReuseAddr = 4,
	#[doc(alias = "SO_KEEPALIVE")]
	KeepAlive = 8,
	#[doc(alias = "SO_SNDBUF")]
	SoSndbuf = 0x1001,
	#[doc(alias = "SO_RCVBUF")]
	SoRcvbuf = 0x1002,
	#[doc(alias = "SO_SNDTIMEO")]
	SoSndtimeo = 0x1005,
	#[doc(alias = "SO_RCVTIMEO")]
	SoRcvtimeo = 0x1006,
	#[doc(alias = "SO_ERROR")]
	SoError = 0x1007,
}

/// Encoding for an IOCTL command, as done in the Linux Kernel.
///
/// See [relevant kernel header](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/include/uapi/asm-generic/ioctl.h?h=v6.15) for reference.
///
/// The goal of this interface is to easily support linux applications that communicate via IOCTL,
/// so linux compatibility is an intended and explicit goal here.
#[bitfield(u32)]
#[derive(PartialEq, Eq)]
pub struct IoCtlCall {
	pub call_nr: u8,

	pub call_type: u8,

	#[bits(14)]
	pub call_size: u16,

	#[bits(2, from = IoCtlDirection::from_bits_truncate, default = IoCtlDirection::empty())]
	pub call_dir: IoCtlDirection,
}

bitflags! {
	/// Direction of an IOCTL call
	#[repr(transparent)]
	#[derive(Debug, Copy, Clone, Default, PartialEq, Eq)]
	pub struct IoCtlDirection: u8 {
		/// IOCTL Write: userland is writing / kernel is reading
		const IOC_WRITE = 1;

		/// IOCTL Read: userland is reading / kernel is writing
		const IOC_READ = 2;
	}
}

impl IoCtlDirection {
	// Required for IoCtlCall
	const fn into_bits(self) -> u8 {
		self.bits()
	}
}

pub(crate) type RawFd = i32;

bitflags! {
	/// Options for opening files
	#[derive(Debug, Copy, Clone, Default)]
	pub struct OpenOption: i32 {
		const O_RDONLY = 0o0000;
		const O_WRONLY = 0o0001;
		const O_RDWR = 0o0002;
		const O_CREAT = 0o0100;
		const O_EXCL = 0o0200;
		const O_TRUNC = 0o1000;
		const O_APPEND = StatusFlags::O_APPEND.bits();
		const O_NONBLOCK = StatusFlags::O_NONBLOCK.bits();
		const O_DIRECT = 0o40000;
		const O_DIRECTORY = 0o200_000;
		/// `O_CLOEXEC` has no functionality in Hermit and will be silently ignored
		const O_CLOEXEC = 0o2_000_000;
	}
}

impl OpenOption {
	/// Returns `true` if the access mode allows reading.
	pub(crate) fn is_readable(self) -> bool {
		!self.contains(Self::O_WRONLY)
	}

	/// Returns `true` if the access mode allows writing.
	pub(crate) fn is_writable(self) -> bool {
		self.intersects(Self::O_WRONLY | Self::O_RDWR)
	}
}

bitflags! {
	/// Options for checking file permissions or existence
	#[derive(Debug, Copy, Clone, Default, Eq, PartialEq)]
	pub struct AccessOption: i32 {
		/// Test for read permission
		const R_OK = 4;
		/// Test for write permission
		const W_OK = 2;
		/// Test for execution permission
		const X_OK = 1;
		/// Test for existence
		const F_OK = 0;
	}
}

impl AccessOption {
	/// Verifies if the current access options are all valid for the provided file access permissions
	pub fn can_access(&self, access_permissions: AccessPermission) -> bool {
		if self.contains(AccessOption::R_OK)
			&& !access_permissions.contains(AccessPermission::S_IRUSR)
			&& !access_permissions.contains(AccessPermission::S_IRGRP)
			&& !access_permissions.contains(AccessPermission::S_IROTH)
		{
			return false;
		}

		if self.contains(AccessOption::W_OK)
			&& !access_permissions.contains(AccessPermission::S_IWUSR)
			&& !access_permissions.contains(AccessPermission::S_IWGRP)
			&& !access_permissions.contains(AccessPermission::S_IWOTH)
		{
			return false;
		}

		if self.contains(AccessOption::X_OK)
			&& !access_permissions.contains(AccessPermission::S_IXUSR)
			&& !access_permissions.contains(AccessPermission::S_IXGRP)
			&& !access_permissions.contains(AccessPermission::S_IXOTH)
		{
			return false;
		}

		true
	}
}

bitflags! {
	/// File status flags.
	#[derive(Debug, Copy, Clone, Default)]
	pub struct StatusFlags: i32 {
		const O_APPEND = 0o2000;
		const O_NONBLOCK = 0o4000;
	}
}

bitflags! {
	#[derive(Debug, Copy, Clone, Default)]
	pub struct PollEvent: i16 {
		const POLLIN = 0x1;
		const POLLPRI = 0x2;
		const POLLOUT = 0x4;
		const POLLERR = 0x8;
		const POLLHUP = 0x10;
		const POLLNVAL = 0x20;
		const POLLRDNORM = 0x040;
		const POLLRDBAND = 0x080;
		const POLLWRNORM = 0x0100;
		const POLLWRBAND = 0x0200;
		const POLLRDHUP = 0x2000;
	}
}

#[repr(C)]
#[derive(Debug, Default, Copy, Clone)]
pub struct PollFd {
	/// File descriptor
	pub fd: RawFd,
	/// Events to look for
	pub events: PollEvent,
	/// Events returned
	pub revents: PollEvent,
}

bitflags! {
	#[derive(Debug, Default, Copy, Clone)]
	pub struct EventFlags: i16 {
		const EFD_SEMAPHORE = 0o1;
		const EFD_NONBLOCK = 0o4000;
		const EFD_CLOEXEC = 0o40000;
	}
}

bitflags! {
	#[derive(Debug, Copy, Clone)]
	pub struct AccessPermission: u32 {
		const S_IFMT = 0o170_000;
		const S_IFSOCK = 0o140_000;
		const S_IFLNK = 0o120_000;
		const S_IFREG = 0o100_000;
		const S_IFBLK = 0o060_000;
		const S_IFDIR = 0o040_000;
		const S_IFCHR = 0o020_000;
		const S_IFIFO = 0o010_000;
		const S_IRUSR = 0o400;
		const S_IWUSR = 0o200;
		const S_IXUSR = 0o100;
		const S_IRWXU = 0o700;
		const S_IRGRP = 0o040;
		const S_IWGRP = 0o020;
		const S_IXGRP = 0o010;
		const S_IRWXG = 0o070;
		const S_IROTH = 0o004;
		const S_IWOTH = 0o002;
		const S_IXOTH = 0o001;
		const S_IRWXO = 0o007;
		// Allow bits unknown to us to be set externally. See bitflags documentation for further explanation.
		const _ = !0;
	}
}

impl Default for AccessPermission {
	fn default() -> Self {
		AccessPermission::from_bits(0o666).unwrap()
	}
}

pub(crate) trait ObjectInterface: Sync + Send {
	/// Check if an IO event is possible
	async fn poll(&self, _event: PollEvent) -> io::Result<PollEvent> {
		Ok(PollEvent::empty())
	}

	/// `async_read` attempts to read `len` bytes from the object references
	/// by the descriptor
	async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
		let _buf = buf;
		Err(Errno::Nosys)
	}

	/// Fills `bufs` in order as a single operation, like `read` does with a contiguous buffer.
	///
	/// The default implementation reads into the buffers one after another. Only the first `read`
	/// may wait for data. Datagram sockets have to override it, because every `read` consumes a
	/// separate datagram.
	async fn read_vectored(&self, bufs: &mut [&mut [u8]]) -> io::Result<usize> {
		let mut total = 0;
		for buf in bufs.iter_mut().filter(|buf| !buf.is_empty()) {
			let buf_len = buf.len();
			let mut read = pin!(self.read(buf));
			let result = if total == 0 {
				read.await
			} else {
				match future::poll_fn(|cx| Ready(read.as_mut().poll(cx))).await {
					Ready(result) => result,
					Pending => break,
				}
			};

			match result {
				Ok(len) => {
					total += len;
					if len < buf_len {
						break;
					}
				}
				Err(_) if total > 0 => break,
				Err(err) => return Err(err),
			}
		}
		Ok(total)
	}

	/// `async_write` attempts to write `len` bytes to the object references
	/// by the descriptor
	async fn write(&self, buf: &[u8]) -> io::Result<usize> {
		let _buf = buf;
		Err(Errno::Nosys)
	}

	/// Writes `bufs` in order as a single operation, like `write` does with the concatenated buffers.
	///
	/// The default implementation writes the buffers one after another. Sockets have to override it,
	/// because every `write` may result in a separate packet.
	async fn write_vectored(&self, bufs: &[&[u8]]) -> io::Result<usize> {
		let mut written = 0;
		for buf in bufs.iter().filter(|buf| !buf.is_empty()) {
			match self.write(buf).await {
				Ok(len) => {
					written += len;
					if len < buf.len() {
						break;
					}
				}
				Err(_) if written > 0 => break,
				Err(err) => return Err(err),
			}
		}
		Ok(written)
	}

	/// `lseek` function repositions the offset of the file descriptor fildes
	async fn lseek(&self, _offset: isize, _whence: SeekWhence) -> io::Result<isize> {
		Err(Errno::Inval)
	}

	/// `fstat`
	async fn fstat(&self) -> io::Result<FileAttr> {
		Err(Errno::Inval)
	}

	/// `getdents` fills the given buffer `buf` with directory entries in the given
	/// [`DirentFormat`].
	/// On success, the number of bytes read is returned. On end of directory, 0 is returned.  On error, -1 is returned
	async fn getdents(
		&self,
		buf: &mut [MaybeUninit<u8>],
		format: DirentFormat,
	) -> io::Result<usize> {
		let _buf = buf;
		let _format = format;
		Err(Errno::Notdir)
	}

	/// `accept` a connection on a socket
	#[cfg(any(feature = "net", feature = "virtio-vsock"))]
	async fn accept(&mut self) -> io::Result<(Arc<async_lock::RwLock<Fd>>, Endpoint)> {
		Err(Errno::Inval)
	}

	/// initiate a connection on a socket
	#[cfg(any(feature = "net", feature = "virtio-vsock"))]
	async fn connect(&mut self, _endpoint: Endpoint) -> io::Result<()> {
		Err(Errno::Inval)
	}

	/// `bind` a name to a socket
	#[cfg(any(feature = "net", feature = "virtio-vsock"))]
	async fn bind(&mut self, _name: ListenEndpoint) -> io::Result<()> {
		Err(Errno::Inval)
	}

	/// `listen` for connections on a socket
	#[cfg(any(feature = "net", feature = "virtio-vsock"))]
	async fn listen(&mut self, _backlog: i32) -> io::Result<()> {
		Err(Errno::Inval)
	}

	/// `setsockopt` sets options on sockets
	#[cfg(any(feature = "net", feature = "virtio-vsock"))]
	async fn setsockopt(
		&self,
		_opt: SocketOption,
		_optval: SocketOptionValue<'_>,
	) -> io::Result<()> {
		Err(Errno::Notsock)
	}

	/// `getsockopt` gets options on sockets
	#[cfg(any(feature = "net", feature = "virtio-vsock"))]
	async fn getsockopt(&self, _opt: SocketOption) -> io::Result<c_int> {
		Err(Errno::Notsock)
	}

	/// `getsockname` gets socket name
	#[cfg(any(feature = "net", feature = "virtio-vsock"))]
	async fn getsockname(&self) -> io::Result<Option<Endpoint>> {
		Ok(None)
	}

	/// `getpeername` get address of connected peer
	#[cfg(any(feature = "net", feature = "virtio-vsock"))]
	#[allow(dead_code)]
	async fn getpeername(&self) -> io::Result<Option<Endpoint>> {
		Ok(None)
	}

	/// Receive a message from a socket
	#[cfg(any(feature = "net", feature = "virtio-vsock"))]
	async fn recvfrom(&self, buf: &mut [u8]) -> io::Result<(usize, Endpoint)> {
		let _buf = buf;
		Err(Errno::Nosys)
	}

	/// Send a message from a socket
	///
	/// The sendto() function shall send a message.
	/// If the socket is a connectionless-mode socket, the message shall
	/// If a peer address has been prespecified, either the message shall
	/// be sent to the address specified by dest_addr (overriding the pre-specified peer
	/// address).
	#[cfg(any(feature = "net", feature = "virtio-vsock"))]
	async fn sendto(&self, buf: &[u8], _endpoint: Endpoint) -> io::Result<usize> {
		let _buf = buf;
		Err(Errno::Nosys)
	}

	/// Shut down part of a full-duplex connection
	#[cfg(any(feature = "net", feature = "virtio-vsock"))]
	async fn shutdown(&self, _how: i32) -> io::Result<()> {
		Err(Errno::Nosys)
	}

	/// Returns the file status flags.
	async fn status_flags(&self) -> io::Result<StatusFlags> {
		Err(Errno::Nosys)
	}

	/// Sets the file status flags.
	async fn set_status_flags(&mut self, _status_flags: StatusFlags) -> io::Result<()> {
		Err(Errno::Nosys)
	}

	/// Truncates the file
	async fn truncate(&self, _size: usize) -> io::Result<()> {
		Err(Errno::Nosys)
	}

	/// Changes access permissions to the file
	async fn chmod(&self, _access_permission: AccessPermission) -> io::Result<()> {
		Err(Errno::Nosys)
	}

	/// Handles an ioctl
	async fn handle_ioctl(&mut self, _cmd: IoCtlCall, _argp: &mut [u8]) -> io::Result<()> {
		Err(Errno::Nosys)
	}

	/// `isatty` returns `true` for a terminal device
	async fn isatty(&self) -> io::Result<bool> {
		Ok(false)
	}

	/// Flushes the object to the storage it lives on.
	async fn fsync(&self) -> io::Result<()> {
		Ok(())
	}
}

pub(crate) fn read(fd: RawFd, buf: &mut [u8]) -> io::Result<usize> {
	let obj = get_object(fd)?;

	if buf.is_empty() {
		return Ok(0);
	}

	block_on(async { obj.read().await.read(buf).await }, None)
}

pub(crate) fn read_vectored(fd: RawFd, bufs: &mut [&mut [u8]]) -> io::Result<usize> {
	let obj = get_object(fd)?;

	if bufs.iter().all(|buf| buf.is_empty()) {
		return Ok(0);
	}

	block_on(async { obj.read().await.read_vectored(bufs).await }, None)
}

/// Flushes a file to the storage it lives on.
pub(crate) fn fsync(fd: RawFd) -> io::Result<()> {
	let obj = get_object(fd)?;

	block_on(async { obj.read().await.fsync().await }, None)
}

pub(crate) fn lseek(fd: RawFd, offset: isize, whence: SeekWhence) -> io::Result<isize> {
	let obj = get_object(fd)?;

	block_on(async { obj.read().await.lseek(offset, whence).await }, None)
}

pub(crate) fn chmod(fd: RawFd, mode: AccessPermission) -> io::Result<()> {
	let obj = get_object(fd)?;

	block_on(async { obj.read().await.chmod(mode).await }, None)
}

pub(crate) fn write(fd: RawFd, buf: &[u8]) -> io::Result<usize> {
	let obj = get_object(fd)?;

	if buf.is_empty() {
		return Ok(0);
	}

	block_on(async { obj.read().await.write(buf).await }, None)
}

pub(crate) fn truncate(fd: RawFd, length: usize) -> io::Result<()> {
	let obj = get_object(fd)?;
	block_on(async { obj.read().await.truncate(length).await }, None)
}

pub(crate) fn write_vectored(fd: RawFd, bufs: &[&[u8]]) -> io::Result<usize> {
	let obj = get_object(fd)?;

	if bufs.iter().all(|buf| buf.is_empty()) {
		return Ok(0);
	}

	block_on(async { obj.read().await.write_vectored(bufs).await }, None)
}

async fn poll_fds(fds: &mut [PollFd]) -> io::Result<u64> {
	let objects = core_scheduler().get_objects(fds.iter().map(|poll_fd| poll_fd.fd));

	future::poll_fn(|cx| {
		let mut counter: u64 = 0;

		for (poll_fd, obj) in fds.iter_mut().zip(&objects) {
			poll_fd.revents = PollEvent::empty();
			// A negative descriptor is ignored.
			if poll_fd.fd < 0 {
				continue;
			}
			// A descriptor that is not open is reported right away.
			let Some(obj) = obj else {
				counter += 1;
				poll_fd.revents = PollEvent::POLLNVAL;
				continue;
			};

			let mut pinned = pin!(async { obj.read().await.poll(poll_fd.events).await });
			if let Ready(Ok(e)) = pinned.as_mut().poll(cx)
				&& !e.is_empty()
			{
				counter += 1;
				poll_fd.revents = e;
			}
		}

		if counter > 0 {
			Ready(Ok(counter))
		} else {
			Pending
		}
	})
	.await
}

/// Wait for some event on a file descriptor.
///
/// The unix-like `poll` waits for one of a set of file descriptors
/// to become ready to perform I/O. The set of file descriptors to be
/// monitored is specified in the `fds` argument, which is an array
/// of structs of `PollFd`.
pub fn poll(fds: &mut [PollFd], timeout: Option<Duration>) -> io::Result<u64> {
	let result = block_on(poll_fds(fds), timeout);
	if let Err(e) = &result
		&& timeout.is_some()
	{
		// A return value of zero indicates that the system call timed out
		if *e == Errno::Again {
			return Ok(0);
		}
	}

	result
}

pub fn fstat(fd: RawFd) -> io::Result<FileAttr> {
	let obj = get_object(fd)?;
	block_on(async { obj.read().await.fstat().await }, None)
}

/// Wait for some event on a file descriptor.
///
/// `eventfd` creates an linux-like "eventfd object" that can be used
/// as an event wait/notify mechanism by user-space applications, and by
/// the kernel to notify user-space applications of events. The
/// object contains an unsigned 64-bit integer counter
/// that is maintained by the kernel. This counter is initialized
/// with the value specified in the argument `initval`.
///
/// As its return value, `eventfd` returns a new file descriptor that
/// can be used to refer to the eventfd object.
///
/// The following values may be bitwise set in flags to change the
/// behavior of `eventfd`:
///
/// `EFD_NONBLOCK`: Set the file descriptor in non-blocking mode
/// `EFD_SEMAPHORE`: Provide semaphore-like semantics for reads
/// from the new file descriptor.
pub fn eventfd(initval: u64, flags: EventFlags) -> io::Result<RawFd> {
	let obj = eventfd::EventFd::new(initval, flags);

	let fd = core_scheduler().insert_object(Arc::new(async_lock::RwLock::new(obj.into())))?;

	Ok(fd)
}

pub(crate) fn get_object(fd: RawFd) -> io::Result<Arc<async_lock::RwLock<Fd>>> {
	core_scheduler().get_object(fd)
}

pub(crate) fn insert_object(obj: Arc<async_lock::RwLock<Fd>>) -> io::Result<RawFd> {
	core_scheduler().insert_object(obj)
}

// The dup system call allocates a new file descriptor that refers
// to the same open file description as the descriptor oldfd. The new
// file descriptor number is guaranteed to be the lowest-numbered
// file descriptor that was unused in the calling process.
pub(crate) fn dup_object(fd: RawFd) -> io::Result<RawFd> {
	core_scheduler().dup_object(fd)
}

pub(crate) fn dup_object2(fd1: RawFd, fd2: RawFd) -> io::Result<RawFd> {
	core_scheduler().dup_object2(fd1, fd2)
}

pub(crate) fn remove_object(fd: RawFd) -> io::Result<Arc<async_lock::RwLock<Fd>>> {
	core_scheduler().remove_object(fd)
}

pub(crate) fn isatty(fd: RawFd) -> io::Result<bool> {
	let obj = get_object(fd)?;
	block_on(async { obj.read().await.isatty().await }, None)
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
	use super::{IoCtlCall, IoCtlDirection};

	#[test]
	fn ioctl_call_correctly_written() {
		let call_nr = 0x12u8;
		let call_type = 0x78u8;
		let call_dir = IoCtlDirection::IOC_WRITE;
		let call_size = 0x423u16;

		let ioctl_call_number = (u32::from(call_size) << 16)
			| (u32::from(call_dir.bits()) << 30)
			| (u32::from(call_type) << 8)
			| u32::from(call_nr);

		let call = IoCtlCall::new()
			.with_call_nr(call_nr)
			.with_call_type(call_type)
			.with_call_dir(call_dir)
			.with_call_size(call_size);

		assert_eq!(ioctl_call_number, call.into_bits());
	}
	#[test]
	fn ioctl_call_correctly_parsed() {
		let ioctl_call_number = 0x8008_667e;

		let call_nr = 0x7eu8;
		let call_type = 0x66u8;
		let call_dir = IoCtlDirection::IOC_READ;
		let call_size = 8u16;

		let parsed = IoCtlCall::from_bits(ioctl_call_number);

		assert_eq!(call_nr, parsed.call_nr());
		assert_eq!(call_type, parsed.call_type());
		assert_eq!(call_dir, parsed.call_dir());
		assert_eq!(call_size, parsed.call_size());
	}
}
