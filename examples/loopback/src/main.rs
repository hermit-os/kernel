//! This example requires setting HERMIT_IP=127.0.0.1

use std::io::{self, IoSliceMut, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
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

	Ok(())
}
