//! This example requires setting HERMIT_IP=127.0.0.1

use std::io::{self, IoSlice, IoSliceMut, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
#[cfg(target_os = "hermit")]
use std::os::fd::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[cfg(target_os = "hermit")]
use hermit as _;
use socket2::{Domain, Socket, Type};

const TO_SEND: &[u8] = b"hello loopback";

fn handle_client(mut stream: TcpStream) -> io::Result<()> {
	let mut buf = [0u8; TO_SEND.len()];
	stream.read_exact(&mut buf)?;
	assert_eq!(&buf, TO_SEND);
	stream.write_all(TO_SEND)
}

/// The client closes its write half with `shutdown(Shutdown::Write)`.
/// The server must see EOF, and the client must still be able to read the reply.
fn half_close(addr: SocketAddr) -> io::Result<()> {
	let done = Arc::new(AtomicBool::new(false));
	let watchdog = {
		let done = done.clone();
		thread::spawn(move || {
			for _ in 0..100 {
				if done.load(Ordering::Relaxed) {
					return;
				}
				thread::sleep(Duration::from_millis(100));
			}
			eprintln!("half-close on {addr}: peer never saw EOF after shutdown(Write)");
			std::process::exit(1);
		})
	};

	let listener = TcpListener::bind(addr)?;
	let t = thread::spawn(move || -> io::Result<Vec<u8>> {
		let mut client = TcpStream::connect(addr)?;
		client.write_all(TO_SEND)?;
		client.shutdown(Shutdown::Write)?;
		let mut reply = Vec::new();
		client.read_to_end(&mut reply)?;
		Ok(reply)
	});

	let (mut socket, _) = listener.accept()?;
	let mut request = Vec::new();
	socket.read_to_end(&mut request)?;
	assert_eq!(request, TO_SEND);
	socket.write_all(TO_SEND)?;
	drop(socket);

	let reply = t.join().unwrap()?;
	assert_eq!(reply, TO_SEND);
	eprintln!("half-close on {addr}: ok");

	done.store(true, Ordering::Relaxed);
	watchdog.join().unwrap();
	Ok(())
}

/// `read_vectored` must return the bytes it has read once the first buffer is full,
/// instead of blocking in the next buffer until more data arrives.
fn read_vectored(addr: SocketAddr) -> io::Result<()> {
	let done = Arc::new(AtomicBool::new(false));
	let watchdog = {
		let done = done.clone();
		thread::spawn(move || {
			for _ in 0..100 {
				if done.load(Ordering::Relaxed) {
					return;
				}
				thread::sleep(Duration::from_millis(100));
			}
			eprintln!("read_vectored on {addr}: blocked although a buffer was already filled");
			std::process::exit(1);
		})
	};

	let listener = TcpListener::bind(addr)?;
	let t = thread::spawn(move || -> io::Result<()> {
		let mut client = TcpStream::connect(addr)?;
		client.write_all(TO_SEND)?;
		// Wait for the reply before sending anything else.
		let mut buf = [0u8; 1];
		client.read_exact(&mut buf)?;
		Ok(())
	});

	let (mut socket, _) = listener.accept()?;
	let mut head = [0u8; TO_SEND.len()];
	let mut tail = [0u8; 64];
	let mut n = 0;
	while n < TO_SEND.len() {
		let mut bufs = [IoSliceMut::new(&mut head[n..]), IoSliceMut::new(&mut tail)];
		n += socket.read_vectored(&mut bufs)?;
	}
	assert_eq!(n, TO_SEND.len());
	assert_eq!(&head, TO_SEND);
	socket.write_all(b"!")?;
	drop(socket);

	t.join().unwrap()?;
	eprintln!("read_vectored on {addr}: ok");

	done.store(true, Ordering::Relaxed);
	watchdog.join().unwrap();
	Ok(())
}

/// `write_vectored` must send all buffers in order, even if they do not fit into the send buffer.
fn write_vectored(addr: SocketAddr) -> io::Result<()> {
	let data = (0..1_000_000u32)
		.map(|i| (i % 251) as u8)
		.collect::<Vec<_>>();

	let listener = TcpListener::bind(addr)?;
	let t = thread::spawn(move || -> io::Result<Vec<u8>> {
		let mut client = TcpStream::connect(addr)?;
		let mut received = Vec::new();
		client.read_to_end(&mut received)?;
		Ok(received)
	});

	let (mut socket, _) = listener.accept()?;
	let (head, body) = data.split_at(13);
	let (body, tail) = body.split_at(600_000);
	let mut bufs = [head, &[], body, tail].map(IoSlice::new);
	let mut bufs = bufs.as_mut_slice();
	while !bufs.is_empty() {
		let n = socket.write_vectored(bufs)?;
		assert_ne!(n, 0);
		IoSlice::advance_slices(&mut bufs, n);
	}
	drop(socket);

	assert!(t.join().unwrap()? == data);
	eprintln!("write_vectored on {addr}: ok");
	Ok(())
}

#[cfg(target_os = "hermit")]
fn iovec(ptr: *const u8, len: usize) -> hermit_abi::iovec {
	hermit_abi::iovec {
		iov_base: ptr.cast_mut().cast(),
		iov_len: len,
	}
}

/// `writev` and `readv` on a UDP socket must transfer all buffers as a single datagram.
#[cfg(target_os = "hermit")]
fn vectored_udp(addr: SocketAddr) -> io::Result<()> {
	let receiver = UdpSocket::bind(addr)?;
	let sender = UdpSocket::bind(SocketAddr::new(addr.ip(), 0))?;
	sender.connect(addr)?;

	let (head, tail) = TO_SEND.split_at(5);
	let iov = [
		iovec(head.as_ptr(), head.len()),
		iovec(std::ptr::null(), 0),
		iovec(tail.as_ptr(), tail.len()),
	];
	for _ in 0..2 {
		let n = unsafe { hermit_abi::writev(sender.as_raw_fd(), iov.as_ptr(), iov.len()) };
		assert_eq!(n, TO_SEND.len() as isize);
	}

	let mut buf = [0u8; 64];
	let n = receiver.recv(&mut buf)?;
	assert_eq!(&buf[..n], TO_SEND);

	// The second datagram is shorter than the buffers, so `readv` must not wait for another one.
	let mut head = [0u8; 3];
	let mut tail = [0u8; 64];
	let iov = [
		iovec(head.as_mut_ptr(), head.len()),
		iovec(std::ptr::null(), 0),
		iovec(tail.as_mut_ptr(), tail.len()),
	];
	let n = unsafe { hermit_abi::readv(receiver.as_raw_fd(), iov.as_ptr(), iov.len()) };
	assert_eq!(n, TO_SEND.len() as isize);
	assert_eq!(head, TO_SEND[..3]);
	assert_eq!(tail[..TO_SEND.len() - 3], TO_SEND[3..]);

	for f in [hermit_abi::readv, hermit_abi::writev] {
		assert_eq!(unsafe { f(sender.as_raw_fd(), std::ptr::null(), 0) }, 0);
	}
	eprintln!("vectored_udp on {addr}: ok");
	Ok(())
}

/// A socket bound before `connect` must connect from the bound address and port.
fn bound_connect(addr: SocketAddr, local: SocketAddr) -> io::Result<()> {
	let listener = TcpListener::bind(addr)?;
	let t = thread::spawn(move || -> io::Result<SocketAddr> {
		let socket = Socket::new(Domain::for_address(addr), Type::STREAM, None)?;
		socket.bind(&local.into())?;
		socket.connect(&addr.into())?;
		let mut client = TcpStream::from(socket);
		let local_addr = client.local_addr()?;
		client.shutdown(Shutdown::Write)?;
		client.read_to_end(&mut Vec::new())?;
		Ok(local_addr)
	});

	let (mut socket, peer) = listener.accept()?;
	socket.read_to_end(&mut Vec::new())?;
	drop(socket);

	let local_addr = t.join().unwrap()?;
	assert_eq!(local_addr, local);
	assert_eq!(peer, local);
	eprintln!("bound connect on {addr}: ok");
	Ok(())
}

#[cfg(target_os = "hermit")]
fn getsockopt(socket: &impl AsRawFd, level: i32, name: i32) -> io::Result<i32> {
	let mut value = 0i32;
	let mut len = size_of::<i32>() as hermit_abi::socklen_t;
	let ret = unsafe {
		hermit_abi::getsockopt(
			socket.as_raw_fd(),
			level,
			name,
			(&raw mut value).cast(),
			&raw mut len,
		)
	};
	if ret < 0 {
		return Err(io::Error::from_raw_os_error(-ret));
	}
	Ok(value)
}

#[cfg(target_os = "hermit")]
fn setsockopt(socket: &impl AsRawFd, level: i32, name: i32, value: i32) -> io::Result<()> {
	let ret = unsafe {
		hermit_abi::setsockopt(
			socket.as_raw_fd(),
			level,
			name,
			(&raw const value).cast(),
			size_of::<i32>() as hermit_abi::socklen_t,
		)
	};
	if ret < 0 {
		return Err(io::Error::from_raw_os_error(-ret));
	}
	Ok(())
}

/// `TCP_KEEPIDLE` can be set independently of `SO_KEEPALIVE` and is inherited by accepted sockets.
/// Unsupported keep-alive options must report an error.
#[cfg(target_os = "hermit")]
fn keepalive_options(addr: SocketAddr) -> io::Result<()> {
	use hermit_abi::{
		EINVAL, ENOPROTOOPT, IPPROTO_TCP, SOL_SOCKET, SO_KEEPALIVE, TCP_KEEPCNT, TCP_KEEPIDLE,
		TCP_KEEPINTVL,
	};

	let listener = TcpListener::bind(addr)?;
	setsockopt(&listener, IPPROTO_TCP, TCP_KEEPIDLE, 42)?;

	let t = thread::spawn(move || TcpStream::connect(addr));
	let (socket, _) = listener.accept()?;
	let client = t.join().unwrap()?;
	assert_eq!(getsockopt(&socket, IPPROTO_TCP, TCP_KEEPIDLE)?, 42);

	setsockopt(&client, SOL_SOCKET, SO_KEEPALIVE, 0)?;
	setsockopt(&client, IPPROTO_TCP, TCP_KEEPIDLE, 60)?;
	assert_eq!(getsockopt(&client, IPPROTO_TCP, TCP_KEEPIDLE)?, 60);
	assert_eq!(getsockopt(&client, SOL_SOCKET, SO_KEEPALIVE)?, 0);

	for invalid in [-1, 0, 32768] {
		let err = setsockopt(&client, IPPROTO_TCP, TCP_KEEPIDLE, invalid).unwrap_err();
		assert_eq!(err.raw_os_error(), Some(EINVAL));
	}
	assert_eq!(getsockopt(&client, IPPROTO_TCP, TCP_KEEPIDLE)?, 60);

	for unsupported in [TCP_KEEPINTVL, TCP_KEEPCNT] {
		let err = setsockopt(&client, IPPROTO_TCP, unsupported, 1).unwrap_err();
		assert_eq!(err.raw_os_error(), Some(ENOPROTOOPT));
		let err = getsockopt(&client, IPPROTO_TCP, unsupported).unwrap_err();
		assert_eq!(err.raw_os_error(), Some(ENOPROTOOPT));
	}

	eprintln!("keepalive_options on {addr}: ok");
	Ok(())
}

/// Dropping a stream must not wait until the peer closes its side, too.
fn close_while_peer_open(addr: SocketAddr) -> io::Result<()> {
	let done = Arc::new(AtomicBool::new(false));
	let watchdog = {
		let done = done.clone();
		thread::spawn(move || {
			for _ in 0..100 {
				if done.load(Ordering::Relaxed) {
					return;
				}
				thread::sleep(Duration::from_millis(100));
			}
			eprintln!("close on {addr}: dropping the stream blocked until the peer closed");
			std::process::exit(1);
		})
	};

	let listener = TcpListener::bind(addr)?;
	let mut client = TcpStream::connect(addr)?;
	let (mut socket, _) = listener.accept()?;

	client.write_all(TO_SEND)?;
	drop(client);

	// The peer still sees the data and EOF while its socket is open.
	let mut request = Vec::new();
	socket.read_to_end(&mut request)?;
	assert_eq!(request, TO_SEND);
	eprintln!("close on {addr}: ok");

	done.store(true, Ordering::Relaxed);
	watchdog.join().unwrap();
	drop(socket);
	Ok(())
}

fn connected_udp_local_addr(addr: SocketAddr) -> io::Result<()> {
	let bind_addr = if addr.is_ipv4() {
		SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
	} else {
		SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0))
	};
	let socket = UdpSocket::bind(bind_addr)?;
	socket.connect(addr)?;
	let local = socket.local_addr()?;
	assert_eq!(local.ip(), addr.ip());
	assert_ne!(local.port(), 0);
	eprintln!("connected UDP local address for {addr}: {local}");
	Ok(())
}

/// Connecting to a port without a listener must fail with `ConnectionRefused`.
fn connect_refused(addr: SocketAddr) -> io::Result<()> {
	let done = Arc::new(AtomicBool::new(false));
	let watchdog = {
		let done = done.clone();
		thread::spawn(move || {
			for _ in 0..100 {
				if done.load(Ordering::Relaxed) {
					return;
				}
				thread::sleep(Duration::from_millis(100));
			}
			eprintln!("connect_refused on {addr}: connect did not return");
			std::process::exit(1);
		})
	};

	let err = TcpStream::connect(addr).expect_err("connected without a listener");
	assert_eq!(
		err.kind(),
		io::ErrorKind::ConnectionRefused,
		"connect_refused on {addr}: {err}"
	);
	eprintln!("connect_refused on {addr}: ok");

	done.store(true, Ordering::Relaxed);
	watchdog.join().unwrap();
	Ok(())
}

fn main() -> io::Result<()> {
	for addr in [
		SocketAddr::from((Ipv4Addr::LOCALHOST, 9975)),
		SocketAddr::from((Ipv6Addr::LOCALHOST, 9975)),
	]
	.into_iter()
	{
		let t = thread::spawn(move || -> io::Result<()> {
			let mut client = TcpStream::connect(addr)?;
			eprintln!("Client successfully connected");
			client.write_all(TO_SEND)?;
			let mut buf = [0u8; TO_SEND.len()];
			client.read_exact(&mut buf)?;
			assert_eq!(&buf, TO_SEND);
			Ok(())
		});

		let listener = TcpListener::bind(addr)?;
		eprintln!("Listening on {addr}");
		let (socket, socket_addr) = listener.accept()?;
		eprintln!("Accepted connection from {socket_addr}");
		handle_client(socket)?;

		t.join().unwrap()?;
	}

	for addr in [
		SocketAddr::from((Ipv4Addr::LOCALHOST, 9976)),
		SocketAddr::from((Ipv6Addr::LOCALHOST, 9976)),
	] {
		half_close(addr)?;
	}

	for addr in [
		SocketAddr::from((Ipv4Addr::LOCALHOST, 9977)),
		SocketAddr::from((Ipv6Addr::LOCALHOST, 9977)),
	] {
		read_vectored(addr)?;
	}

	for (addr, local) in [
		(
			SocketAddr::from((Ipv4Addr::LOCALHOST, 9978)),
			SocketAddr::from((Ipv4Addr::LOCALHOST, 9979)),
		),
		(
			SocketAddr::from((Ipv6Addr::LOCALHOST, 9978)),
			SocketAddr::from((Ipv6Addr::LOCALHOST, 9979)),
		),
	] {
		bound_connect(addr, local)?;
	}

	#[cfg(target_os = "hermit")]
	for addr in [
		SocketAddr::from((Ipv4Addr::LOCALHOST, 9980)),
		SocketAddr::from((Ipv6Addr::LOCALHOST, 9980)),
	] {
		keepalive_options(addr)?;
	}

	for addr in [
		SocketAddr::from((Ipv4Addr::LOCALHOST, 9979)),
		SocketAddr::from((Ipv6Addr::LOCALHOST, 9979)),
	] {
		close_while_peer_open(addr)?;
	}

	for addr in [
		SocketAddr::from((Ipv4Addr::LOCALHOST, 9978)),
		SocketAddr::from((Ipv6Addr::LOCALHOST, 9978)),
	] {
		connect_refused(addr)?;
	}

	for addr in [
		SocketAddr::from((Ipv4Addr::LOCALHOST, 9981)),
		SocketAddr::from((Ipv6Addr::LOCALHOST, 9981)),
	] {
		connected_udp_local_addr(addr)?;
	}

	for addr in [
		SocketAddr::from((Ipv4Addr::LOCALHOST, 9982)),
		SocketAddr::from((Ipv6Addr::LOCALHOST, 9982)),
	] {
		write_vectored(addr)?;
		#[cfg(target_os = "hermit")]
		vectored_udp(addr)?;
	}

	Ok(())
}
