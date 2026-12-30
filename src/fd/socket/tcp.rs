use alloc::collections::BTreeSet;
use alloc::sync::Arc;
use core::ffi::c_int;
use core::future;
use core::sync::atomic::{AtomicU16, Ordering};
use core::task::Poll;

use hermit_sync::SpinMutex;
use smoltcp::iface;
use smoltcp::socket::tcp;
use smoltcp::time::Duration;
use smoltcp::wire::{IpEndpoint, IpListenEndpoint, Ipv4Address, Ipv6Address};

use super::{DEFAULT_BACKLOG, SHUT_RD, SHUT_RDWR, SHUT_WR, SOMAXCONN};
use crate::config::DEFAULT_TCP_KEEPIDLE;
use crate::errno::Errno;
use crate::executor::network::{Handle, NIC, wake_network_waker};
use crate::fd::{
	self, Endpoint, Fd, IoCtlCall, ListenEndpoint, ObjectInterface, PollEvent, SocketOption,
	SocketOptionSocket, SocketOptionTcp, SocketOptionValue,
};
use crate::io;
use crate::syscalls::socket::Af;

/// Upper limit for `TCP_KEEPIDLE` in seconds, as on Linux.
const MAX_TCP_KEEPIDLE: u16 = 0x7fff;

fn get_ephemeral_port() -> u16 {
	static LOCAL_ENDPOINT_LOCK: SpinMutex<u16> = SpinMutex::new(49152);

	let mut guard = LOCAL_ENDPOINT_LOCK.lock();
	*guard += 1;
	if *guard == 0 {
		*guard = 1024;
	}
	*guard
}

pub struct Socket {
	handle: BTreeSet<Handle>,
	endpoint: IpEndpoint,
	is_nonblocking: bool,
	is_listen: bool,
	/// `TCP_KEEPIDLE` in seconds. Only has an effect while `SO_KEEPALIVE` is enabled.
	keep_idle: AtomicU16,
}

/// Fills `bufs` with the received data and returns the number of bytes.
fn recv_into(socket: &mut tcp::Socket<'_>, bufs: &mut [&mut [u8]]) -> io::Result<usize> {
	let mut received = 0;
	for buf in bufs {
		// Without data, `recv_slice` reports an error if the peer has closed the connection.
		if !socket.can_recv() {
			break;
		}
		received += socket.recv_slice(buf).map_err(|_| Errno::Io)?;
	}
	Ok(received)
}

/// Enqueues `bufs` without the first `skip` bytes and returns the number of enqueued bytes.
///
/// All buffers are enqueued before the network stack runs again, so that they can share a segment.
fn send_from(socket: &mut tcp::Socket<'_>, bufs: &[&[u8]], mut skip: usize) -> io::Result<usize> {
	let mut sent = 0;
	for buf in bufs {
		let Some(buf) = buf.get(skip..) else {
			skip -= buf.len();
			continue;
		};
		skip = 0;

		let len = socket.send_slice(buf).map_err(|_| Errno::Io)?;
		sent += len;
		if len < buf.len() {
			break;
		}
	}
	Ok(sent)
}

impl Socket {
	pub fn new(h: Handle, domain: Af) -> Self {
		let mut handle = BTreeSet::new();
		handle.insert(h);

		let endpoint = if domain == Af::Inet {
			IpEndpoint::new(Ipv4Address::UNSPECIFIED.into(), 0)
		} else if domain == Af::Inet6 {
			IpEndpoint::new(Ipv6Address::UNSPECIFIED.into(), 0)
		} else {
			panic!("Unsupported domain for TCP socket: {domain:?}");
		};

		Self {
			handle,
			endpoint,
			is_nonblocking: false,
			is_listen: false,
			keep_idle: AtomicU16::new(DEFAULT_TCP_KEEPIDLE),
		}
	}

	fn keep_idle(&self) -> Duration {
		Duration::from_secs(self.keep_idle.load(Ordering::Relaxed).into())
	}

	fn with<R>(&self, f: impl FnOnce(&mut tcp::Socket<'_>) -> R) -> R {
		let mut guard = NIC.lock();
		let nic = guard.as_nic_mut().unwrap();
		let r = f(nic.get_mut_socket::<tcp::Socket<'_>>(*self.handle.first().unwrap()));
		wake_network_waker();
		r
	}

	fn with_context<R>(&self, f: impl FnOnce(&mut tcp::Socket<'_>, &mut iface::Context) -> R) -> R {
		let mut guard = NIC.lock();
		let nic = guard.as_nic_mut().unwrap();
		let (s, cx) = nic.get_socket_and_context::<tcp::Socket<'_>>(*self.handle.first().unwrap());
		let r = f(s, cx);
		wake_network_waker();
		r
	}
}

impl ObjectInterface for Socket {
	async fn poll(&self, event: PollEvent) -> io::Result<PollEvent> {
		future::poll_fn(|cx| {
			let mut guard = NIC.lock();
			let nic = guard.as_nic_mut().unwrap();

			for handle in self.handle.iter() {
				let socket = nic.get_mut_socket::<tcp::Socket<'_>>(*handle);
				match socket.state() {
					tcp::State::Closed | tcp::State::Closing => {
						let available = PollEvent::POLLOUT
							| PollEvent::POLLWRNORM
							| PollEvent::POLLWRBAND
							| PollEvent::POLLIN
							| PollEvent::POLLRDNORM
							| PollEvent::POLLRDBAND;

						let ret = event & available;

						if ret.is_empty() {
							return Poll::Ready(Ok(PollEvent::POLLHUP));
						} else {
							return Poll::Ready(Ok(ret));
						}
					}
					tcp::State::TimeWait => {
						return Poll::Ready(Ok(PollEvent::POLLHUP));
					}
					tcp::State::Listen => {
						socket.register_recv_waker(cx.waker());
						socket.register_send_waker(cx.waker());
					}
					_ => {
						let mut available = PollEvent::empty();

						if socket.can_recv()
							|| socket.may_recv() && self.is_listen
							|| socket.state() == tcp::State::CloseWait
						{
							// In case, we just establish a fresh connection in non-blocking mode, we try to read data.
							available.insert(
								PollEvent::POLLIN | PollEvent::POLLRDNORM | PollEvent::POLLRDBAND,
							);
						}

						// After `shutdown(SHUT_WR)`, a write fails right away instead of blocking.
						if socket.can_send()
							|| matches!(socket.state(), tcp::State::FinWait1 | tcp::State::FinWait2)
						{
							available.insert(
								PollEvent::POLLOUT | PollEvent::POLLWRNORM | PollEvent::POLLWRBAND,
							);
						}

						let ret = event & available;

						if ret.is_empty() {
							if event.intersects(
								PollEvent::POLLIN | PollEvent::POLLRDNORM | PollEvent::POLLRDBAND,
							) {
								socket.register_recv_waker(cx.waker());
							}

							if event.intersects(
								PollEvent::POLLOUT | PollEvent::POLLWRNORM | PollEvent::POLLWRBAND,
							) {
								socket.register_send_waker(cx.waker());
							}
						} else {
							return Poll::Ready(Ok(ret));
						}
					}
				};
			}

			Poll::Pending
		})
		.await
	}

	async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
		self.read_vectored(&mut [buf]).await
	}

	async fn read_vectored(&self, bufs: &mut [&mut [u8]]) -> io::Result<usize> {
		future::poll_fn(|cx| {
			self.with(|socket| {
				let state = socket.state();
				match state {
					tcp::State::Closed => Poll::Ready(Ok(0)),
					tcp::State::Listen => Poll::Ready(Err(Errno::Io)),
					_ => {
						if socket.can_recv() {
							Poll::Ready(recv_into(socket, bufs))
						} else if matches!(
							state,
							tcp::State::CloseWait
								| tcp::State::Closing
								| tcp::State::LastAck
								| tcp::State::TimeWait
						) {
							// The peer has closed its sending half and no data are left
							// in the receive buffer => return 0 to signal EOF
							Poll::Ready(Ok(0))
						} else if self.is_nonblocking {
							Poll::Ready(Err(Errno::Again))
						} else {
							socket.register_recv_waker(cx.waker());
							Poll::Pending
						}
					}
				}
			})
		})
		.await
	}

	async fn write(&self, buf: &[u8]) -> io::Result<usize> {
		self.write_vectored(&[buf]).await
	}

	async fn write_vectored(&self, bufs: &[&[u8]]) -> io::Result<usize> {
		let len = bufs.iter().map(|buf| buf.len()).sum::<usize>();
		let mut pos: usize = 0;

		while pos < len {
			let n = future::poll_fn(|cx| {
				self.with(|socket| {
					match socket.state() {
						tcp::State::Closed | tcp::State::Closing => Poll::Ready(Ok(0)),
						tcp::State::FinWait1
						| tcp::State::FinWait2
						| tcp::State::Listen
						| tcp::State::TimeWait => Poll::Ready(Err(Errno::Io)),
						_ => {
							if socket.can_send() {
								Poll::Ready(send_from(socket, bufs, pos))
							} else if pos > 0 {
								// we already send some data => return 0 as signal to stop the
								// async write
								Poll::Ready(Ok(0))
							} else if self.is_nonblocking {
								Poll::Ready(Err(Errno::Again))
							} else {
								socket.register_send_waker(cx.waker());
								Poll::Pending
							}
						}
					}
				})
			})
			.await?;

			if n == 0 {
				break;
			}

			pos += n;
		}

		Ok(pos)
	}

	async fn bind(&mut self, endpoint: ListenEndpoint) -> io::Result<()> {
		#[allow(irrefutable_let_patterns)]
		let ListenEndpoint::Ip(endpoint) = endpoint else {
			return Err(Errno::Io);
		};

		self.endpoint.port = endpoint.port;
		if let Some(addr) = endpoint.addr {
			self.endpoint.addr = addr;
		}
		Ok(())
	}

	async fn connect(&mut self, endpoint: Endpoint) -> io::Result<()> {
		#[allow(irrefutable_let_patterns)]
		let Endpoint::Ip(endpoint) = endpoint else {
			return Err(Errno::Io);
		};

		let local_endpoint = IpListenEndpoint {
			addr: (!self.endpoint.addr.is_unspecified()).then_some(self.endpoint.addr),
			port: match self.endpoint.port {
				0 => get_ephemeral_port(),
				port => port,
			},
		};
		self.with_context(|socket, cx| socket.connect(cx, endpoint, local_endpoint))
			.map_err(|_| Errno::Io)?;

		future::poll_fn(|cx| {
			self.with(|socket| match socket.state() {
				// smoltcp closes the socket when the peer answers the SYN with a RST,
				// i.e., when nothing listens on the remote port.
				tcp::State::Closed | tcp::State::TimeWait => Poll::Ready(Err(Errno::Connrefused)),
				tcp::State::Listen => Poll::Ready(Err(Errno::Io)),
				tcp::State::SynSent | tcp::State::SynReceived => {
					socket.register_send_waker(cx.waker());
					Poll::Pending
				}
				_ => Poll::Ready(Ok(())),
			})
		})
		.await
	}

	async fn accept(&mut self) -> io::Result<(Arc<async_lock::RwLock<Fd>>, Endpoint)> {
		if !self.is_listen {
			self.listen(DEFAULT_BACKLOG).await?;
		}

		let connection_handle = future::poll_fn(|cx| {
			let mut guard = NIC.lock();
			let nic = guard.as_nic_mut().unwrap();

			let socket_handle = self
				.handle
				.extract_if(.., |handle| {
					let socket = nic.get_mut_socket::<tcp::Socket<'_>>(*handle);

					// We are checking not only for ESTABLISHED, but also for CLOSE-WAIT.
					//
					// CLOSE-WAIT may occur here when the other side connects to us and
					// immediately closes their transmit half (our receive half),
					// potentially sending something in between. It is still useful for
					// the application to be able to read any received data and to send a
					// response.
					socket.may_send()
				})
				.next();

			if let Some(handle) = socket_handle {
				Poll::Ready(Ok(handle))
			} else if self.is_nonblocking {
				Poll::Ready(Err(Errno::Again))
			} else {
				for handle in self.handle.iter() {
					let s = nic.get_mut_socket::<tcp::Socket<'_>>(*handle);
					s.register_recv_waker(cx.waker());
				}

				Poll::Pending
			}
		})
		.await?;

		let mut guard = NIC.lock();
		let nic = guard.as_nic_mut().map_err(|_| Errno::Io)?;
		let socket = nic.get_mut_socket::<tcp::Socket<'_>>(connection_handle);
		socket.set_keep_alive(Some(self.keep_idle()));
		let endpoint = Endpoint::Ip(socket.remote_endpoint().unwrap());
		let nagle_enabled = socket.nagle_enabled();

		// fill up queue for pending connections
		let new_handle = nic.create_tcp_handle().unwrap();
		self.handle.insert(new_handle);
		let socket = nic.get_mut_socket::<tcp::Socket<'_>>(new_handle);
		socket.set_nagle_enabled(nagle_enabled);
		socket.listen(self.endpoint.port).map_err(|_| Errno::Io)?;

		let mut handle = BTreeSet::new();
		handle.insert(connection_handle);

		let socket = Socket {
			handle,
			endpoint: self.endpoint,
			is_nonblocking: self.is_nonblocking,
			is_listen: false,
			keep_idle: AtomicU16::new(self.keep_idle.load(Ordering::Relaxed)),
		};

		Ok((Arc::new(async_lock::RwLock::new(socket.into())), endpoint))
	}

	async fn getpeername(&self) -> io::Result<Option<Endpoint>> {
		Ok(self
			.with(|socket| socket.remote_endpoint())
			.map(Endpoint::Ip))
	}

	async fn getsockname(&self) -> io::Result<Option<Endpoint>> {
		Ok(self
			.with(|socket| {
				if let Some(endpoint) = socket.local_endpoint() {
					Some(endpoint)
				} else {
					Some(self.endpoint)
				}
			})
			.map(Endpoint::Ip))
	}

	async fn listen(&mut self, backlog: i32) -> io::Result<()> {
		let nagle_enabled = self.with(|socket| socket.nagle_enabled());
		let mut guard = NIC.lock();
		let nic = guard.as_nic_mut().unwrap();

		let socket = nic.get_mut_socket::<tcp::Socket<'_>>(*self.handle.first().unwrap());

		if socket.is_open() {
			return Err(Errno::Io);
		}

		if backlog <= 0 {
			return Err(Errno::Inval);
		}

		socket.listen(self.endpoint.port).map_err(|_| Errno::Io)?;

		self.is_listen = true;

		for _ in 1..backlog.min(SOMAXCONN) {
			let handle = nic.create_tcp_handle().unwrap();

			let s = nic.get_mut_socket::<tcp::Socket<'_>>(handle);
			s.set_nagle_enabled(nagle_enabled);
			s.listen(self.endpoint.port).map_err(|_| Errno::Io)?;

			self.handle.insert(handle);
		}

		Ok(())
	}

	async fn setsockopt(&self, opt: SocketOption, optval: SocketOptionValue<'_>) -> io::Result<()> {
		let mut guard = NIC.lock();
		let nic = guard.as_nic_mut().unwrap();

		match opt {
			SocketOption::TcpOption(SocketOptionTcp::TcpNoDelay) => {
				let nodelay: bool = (&optval).try_into()?;
				for handle in self.handle.iter().copied() {
					let socket = nic.get_mut_socket::<tcp::Socket<'_>>(handle);
					socket.set_nagle_enabled(!nodelay);
				}
				Ok(())
			}
			SocketOption::TcpOption(SocketOptionTcp::KeepIdle) => {
				let keep_idle: i32 = (&optval).try_into()?;
				let keep_idle = u16::try_from(keep_idle)
					.ok()
					.filter(|secs| (1..=MAX_TCP_KEEPIDLE).contains(secs))
					.ok_or(Errno::Inval)?;
				self.keep_idle.store(keep_idle, Ordering::Relaxed);

				for handle in self.handle.iter().copied() {
					let socket = nic.get_mut_socket::<tcp::Socket<'_>>(handle);
					if socket.keep_alive().is_some() {
						socket.set_keep_alive(Some(self.keep_idle()));
					}
				}

				Ok(())
			}
			// smoltcp sends all probes at the same interval and does not count them.
			SocketOption::TcpOption(SocketOptionTcp::KeepIntvl | SocketOptionTcp::KeepCnt) => {
				Err(Errno::Noprotoopt)
			}
			SocketOption::SocketOption(SocketOptionSocket::KeepAlive) => {
				let keepalive: bool = (&optval).try_into()?;
				let keepalive = keepalive.then(|| self.keep_idle());

				for i in self.handle.iter() {
					let socket = nic.get_mut_socket::<tcp::Socket<'_>>(*i);
					socket.set_keep_alive(keepalive);
				}

				Ok(())
			}
			other => {
				warn!("TCP: unsupported option {other:?}");
				Err(Errno::Inval)
			}
		}
	}

	async fn getsockopt(&self, opt: SocketOption) -> io::Result<c_int> {
		let mut guard = NIC.lock();
		let nic = guard.as_nic_mut().unwrap();
		let socket = nic.get_mut_socket::<tcp::Socket<'_>>(*self.handle.first().unwrap());

		match opt {
			SocketOption::TcpOption(SocketOptionTcp::TcpNoDelay) => {
				Ok((!socket.nagle_enabled()).into())
			}
			SocketOption::TcpOption(SocketOptionTcp::KeepIdle) => {
				Ok(self.keep_idle.load(Ordering::Relaxed).into())
			}
			SocketOption::TcpOption(SocketOptionTcp::KeepIntvl | SocketOptionTcp::KeepCnt) => {
				Err(Errno::Noprotoopt)
			}
			SocketOption::SocketOption(SocketOptionSocket::KeepAlive) => {
				Ok(socket.keep_alive().is_some().into())
			}
			SocketOption::SocketOption(SocketOptionSocket::SoSndbuf) => {
				Ok(c_int::try_from(socket.send_capacity()).unwrap())
			}
			SocketOption::SocketOption(SocketOptionSocket::SoRcvbuf) => {
				Ok(c_int::try_from(socket.recv_capacity()).unwrap())
			}
			// mio/tokio query SO_ERROR after a nonblocking connect: 0 means connected.
			// smoltcp keeps no pending socket error; a refused or reset connection
			// attempt leaves the socket closed.
			SocketOption::SocketOption(SocketOptionSocket::SoError) => Ok(match socket.state() {
				tcp::State::Closed | tcp::State::TimeWait => Errno::Connrefused as c_int,
				_ => 0,
			}),
			other => {
				warn!("TCP: unsupported option {other:?}");
				Err(Errno::Inval)
			}
		}
	}

	async fn shutdown(&self, how: i32) -> io::Result<()> {
		match how {
			SHUT_RD /* Read  */ => Ok(()),
			SHUT_WR /* Write */ | SHUT_RDWR /* Both */ => {
				// Send a FIN, so that the peer sees EOF. smoltcp keeps the
				// receive half open (FIN-WAIT-1/2), so we can still read the reply.
				if !self.is_listen {
					self.with(|socket| socket.close());
				}
				Ok(())
			}
			_ => Err(Errno::Inval),
		}
	}

	async fn status_flags(&self) -> io::Result<fd::StatusFlags> {
		let status_flags = if self.is_nonblocking {
			fd::StatusFlags::O_NONBLOCK
		} else {
			fd::StatusFlags::empty()
		};

		Ok(status_flags)
	}

	async fn set_status_flags(&mut self, status_flags: fd::StatusFlags) -> io::Result<()> {
		self.is_nonblocking = status_flags.contains(fd::StatusFlags::O_NONBLOCK);
		Ok(())
	}

	async fn handle_ioctl(&mut self, cmd: IoCtlCall, argp: &mut [u8]) -> io::Result<()> {
		crate::socket_handle_ioctl!(self, cmd, argp)
	}
}

impl Drop for Socket {
	fn drop(&mut self) {
		// Like on Linux, closing does not wait until the peer closes its side, too.
		// The network stack keeps the socket until the connection is shut down.
		let mut guard = NIC.lock();
		let nic = guard.as_nic_mut().unwrap();
		for h in self.handle.iter() {
			nic.close_tcp_handle(*h);
		}
		drop(guard);
		wake_network_waker();
	}
}
