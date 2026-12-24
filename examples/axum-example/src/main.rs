use std::fmt::Write as _;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Instant, SystemTime};

use axum::extract::{Query, State};
use axum::http::header::ACCEPT;
use axum::http::HeaderMap;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::serve::ListenerExt;
use axum::{Json, Router};
use chrono::{DateTime, SecondsFormat, Utc};
#[cfg(target_os = "hermit")]
use hermit as _;
use serde::{Deserialize, Serialize};
use tokio::{io, net};

mod built_info {
	include!(concat!(env!("OUT_DIR"), "/built.rs"));
}

struct AppState {
	started: Instant,
	requests: AtomicU64,
}

#[derive(Serialize)]
struct Info {
	name: &'static str,
	version: &'static str,
	built: &'static str,
	git_commit: Option<&'static str>,
	git_dirty: Option<bool>,
	rustc: &'static str,
	target: &'static str,
	profile: &'static str,
	os: &'static str,
	cpus: usize,
	server_time: String,
	uptime_secs: u64,
	requests: u64,
}

impl Info {
	fn collect(state: &AppState) -> Self {
		Self {
			name: built_info::PKG_NAME,
			version: built_info::PKG_VERSION,
			built: built_info::BUILT_TIME_UTC,
			git_commit: built_info::GIT_COMMIT_HASH_SHORT,
			git_dirty: built_info::GIT_DIRTY,
			rustc: built_info::RUSTC_VERSION,
			target: built_info::TARGET,
			profile: built_info::PROFILE,
			os: std::env::consts::OS,
			cpus: thread::available_parallelism().map_or(1, |n| n.get()),
			server_time: DateTime::<Utc>::from(SystemTime::now())
				.to_rfc3339_opts(SecondsFormat::Secs, true),
			uptime_secs: state.started.elapsed().as_secs(),
			requests: state.requests.load(Ordering::Relaxed),
		}
	}
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> io::Result<()> {
	println!("Testing axum...");

	let state = Arc::new(AppState {
		started: Instant::now(),
		requests: AtomicU64::new(0),
	});

	let app = Router::new()
		.route("/", get(root))
		.route("/api/info", get(info))
		.route("/healthz", get(healthz))
		.route("/bytes", get(bytes))
		.with_state(state);

	let listener = net::TcpListener::bind("0.0.0.0:9975")
		.await?
		.tap_io(|stream| {
			let _ = stream.set_nodelay(true);
		});
	axum::serve(listener, app).await?;

	Ok(())
}

/// Serves the demo page to browsers and a plain greeting to other clients.
async fn root(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
	state.requests.fetch_add(1, Ordering::Relaxed);

	let wants_html = headers
		.get(ACCEPT)
		.and_then(|accept| accept.to_str().ok())
		.is_some_and(|accept| accept.contains("text/html"));

	if wants_html {
		Html(render_page(&Info::collect(&state))).into_response()
	} else {
		"Hello, world!\n".into_response()
	}
}

async fn info(State(state): State<Arc<AppState>>) -> Json<Info> {
	state.requests.fetch_add(1, Ordering::Relaxed);
	Json(Info::collect(&state))
}

async fn healthz() -> &'static str {
	"ok\n"
}

fn render_page(info: &Info) -> String {
	let commit = match (info.git_commit, info.git_dirty) {
		(Some(hash), Some(true)) => format!("{hash} (dirty)"),
		(Some(hash), _) => hash.to_owned(),
		(None, _) => "unknown".to_owned(),
	};

	let rows = [
		("Application", format!("{} {}", info.name, info.version)),
		("Built", info.built.to_owned()),
		("Git commit", commit),
		("Compiler", info.rustc.to_owned()),
		("Target", format!("{} ({})", info.target, info.profile)),
		("Operating system", info.os.to_owned()),
		("CPUs", info.cpus.to_string()),
		("Server time", info.server_time.clone()),
		("Uptime", format_uptime(info.uptime_secs)),
		("Requests", info.requests.to_string()),
	];

	let mut table = String::new();
	for (key, value) in rows {
		writeln!(table, "<tr><th>{key}</th><td>{value}</td></tr>").unwrap();
	}

	format!(
		r#"<!DOCTYPE html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>Hermit axum demo</title>
<style>
body {{ font-family: system-ui, sans-serif; max-width: 44rem; margin: 3rem auto; padding: 0 1rem; color: #1f2328; }}
h1 {{ margin-bottom: 0.25rem; }}
p.lead {{ color: #59636e; margin-top: 0; }}
table {{ border-collapse: collapse; width: 100%; margin: 1.5rem 0; }}
th, td {{ text-align: left; padding: 0.5rem 0.75rem; border-bottom: 1px solid #d1d9e0; }}
th {{ width: 12rem; color: #59636e; font-weight: 500; }}
td {{ font-family: ui-monospace, monospace; }}
a {{ color: #0969da; }}
</style>
</head>
<body>
<h1>Hello from Hermit 🦀</h1>
<p class="lead">This page is served by an <a href="https://github.com/tokio-rs/axum">axum</a> web server running directly on the <a href="https://hermit-os.org">Hermit</a> unikernel.</p>
<table>
{table}</table>
<p>Endpoints: <a href="/api/info">/api/info</a> (JSON), <a href="/healthz">/healthz</a>, <a href="/bytes?len=256">/bytes?len=256</a></p>
</body>
</html>
"#
	)
}

fn format_uptime(secs: u64) -> String {
	let (days, rest) = (secs / 86400, secs % 86400);
	let (hours, rest) = (rest / 3600, rest % 3600);
	let (minutes, seconds) = (rest / 60, rest % 60);
	if days > 0 {
		format!("{days}d {hours}h {minutes}m {seconds}s")
	} else if hours > 0 {
		format!("{hours}h {minutes}m {seconds}s")
	} else if minutes > 0 {
		format!("{minutes}m {seconds}s")
	} else {
		format!("{seconds}s")
	}
}

#[derive(Deserialize)]
struct Bytes {
	len: usize,
}

async fn bytes(Query(Bytes { len }): Query<Bytes>) -> String {
	const SEPARATOR: &str = ", ";
	const USIZE_BITS: usize = usize::BITS as usize;
	const BITS_PER_HEX_DIGIT: usize = 4;

	let mut s = String::with_capacity(len);
	let mut buffer = String::with_capacity(SEPARATOR.len() + (USIZE_BITS / BITS_PER_HEX_DIGIT));
	let mut range = 0usize..;
	let mut remaining_len;

	loop {
		let i = range.next().unwrap();
		if i != 0 {
			buffer.push_str(SEPARATOR);
		}
		write!(&mut buffer, "{i:x}").unwrap();
		remaining_len = s.capacity() - s.len();

		if remaining_len <= buffer.len() {
			break;
		}

		s.extend(buffer.drain(..));
	}

	s.push_str(&"x".repeat(remaining_len - 1));
	s.push('X');

	s
}
