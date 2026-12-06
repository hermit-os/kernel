//! This example requires setting HERMIT_IP=127.0.0.1

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

#[cfg(target_os = "hermit")]
use hermit as _;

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

	Ok(())
}
