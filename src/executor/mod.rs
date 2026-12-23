#[cfg(feature = "alloc-stats")]
mod alloc_stats;
#[cfg(feature = "net")]
pub(crate) mod device;
#[cfg(feature = "net")]
pub(crate) mod network;
pub(crate) mod task;
#[cfg(feature = "virtio-vsock")]
pub(crate) mod vsock;

use alloc::sync::Arc;
use alloc::task::Wake;
use core::pin::pin;
use core::sync::atomic::{AtomicU32, Ordering};
use core::task::{Context, Poll, Waker};
use core::time::Duration;

use crossbeam_utils::Backoff;
use hermit_sync::without_interrupts;

use crate::arch::kernel::core_local;
use crate::arch::kernel::processor::get_timer_ticks;
use crate::errno::Errno;
use crate::executor::task::AsyncTask;
use crate::io;
use crate::synch::futex::*;

/// WakerRegistration is derived from smoltcp's
/// implementation.
#[derive(Debug)]
pub(crate) struct WakerRegistration {
	waker: Option<Waker>,
}

impl WakerRegistration {
	pub const fn new() -> Self {
		Self { waker: None }
	}

	/// Register a waker. Overwrites the previous waker, if any.
	pub fn register(&mut self, w: &Waker) {
		match &self.waker {
			// Optimization: If both the old and new Wakers wake the same task, we can simply
			// keep the old waker, skipping the clone.
			Some(w2) if (w2.will_wake(w)) => {}
			// In all other cases
			// - we have no waker registered
			// - we have a waker registered but it's for a different task.
			// then clone the new waker and store it
			_ => self.waker = Some(w.clone()),
		}
	}

	/// Wake the registered waker, if any.
	#[allow(dead_code)]
	pub fn wake(&mut self) {
		let Some(w) = self.waker.take() else {
			return;
		};

		w.wake();
	}
}

pub(crate) struct TaskNotify {
	/// Futex to wakeup a single task
	futex: AtomicU32,
}

impl TaskNotify {
	pub const fn new() -> Self {
		Self {
			futex: AtomicU32::new(0),
		}
	}

	fn reset(&self) {
		self.futex.store(0, Ordering::Relaxed);
	}

	fn is_notified(&self) -> bool {
		self.futex.load(Ordering::Relaxed) != 0
	}

	pub fn wait(&self, deadline: Option<u64>) {
		// Wait for a futex and reset the value to zero. If the value
		// is not zero, someone already wanted to wakeup a task and stored another
		// value to the futex address. In this case, the function directly returns
		// and doesn't block.
		let _ = futex_wait_and_set(&self.futex, 0, deadline, Flags::empty(), 0);
	}
}

impl Wake for TaskNotify {
	fn wake(self: Arc<Self>) {
		self.wake_by_ref();
	}

	fn wake_by_ref(self: &Arc<Self>) {
		let _ = futex_wake_or_set(&self.futex, 1, u32::MAX);
	}
}

/// Runs up to three ticks of the core-local executor.
///
/// Returns `true` if every tick ran a task, i.e. the executor likely still has
/// runnable tasks and the core should not halt yet (see #2729).
pub(crate) fn run() -> bool {
	without_interrupts(|| {
		// FIXME: We currently have no more than 3 tasks at a time, so this is fine.
		// Ideally, we would set this value to 200, but the network task currently immediately wakes up again.
		// This would lead to the network task being polled 200 times back to back, slowing things down considerably.
		for _ in 0..3 {
			if !core_local::ex().try_tick() {
				return false;
			}
		}
		true
	})
}

/// Spawns a future on the executor.
#[cfg_attr(
	not(any(
		feature = "alloc-stats",
		feature = "shell",
		feature = "net",
		feature = "virtio-vsock"
	)),
	expect(dead_code)
)]
pub(crate) fn spawn<F>(future: F)
where
	F: Future<Output = ()> + Send + 'static,
{
	core_local::ex().spawn(AsyncTask::new(future)).detach();
}

pub fn init() {
	#[cfg(feature = "net")]
	network::init();
	#[cfg(feature = "virtio-vsock")]
	vsock::init();
	#[cfg(feature = "alloc-stats")]
	alloc_stats::init();
}

/// Blocks the current thread on `f`, running the executor when idling.
pub(crate) fn block_on<F, T>(future: F, timeout: Option<Duration>) -> io::Result<T>
where
	F: Future<Output = io::Result<T>>,
{
	let backoff = Backoff::new();
	let deadline = timeout.and_then(|duration| {
		u64::try_from(duration.as_micros())
			.ok()
			.and_then(|us| get_timer_ticks().checked_add(us))
	});
	let mut future = pin!(future);

	// Most futures complete immediately, so they don't need the task's waker.
	// Unit tests have no scheduler, so `block_on` only works there for futures,
	// which complete on the first poll.
	if let Poll::Ready(t) = future
		.as_mut()
		.poll(&mut Context::from_waker(Waker::noop()))
	{
		return t;
	}

	let task_notify = core_local::core_scheduler().task_notify();
	let waker = task_notify.clone().into();
	let mut cx = Context::from_waker(&waker);

	loop {
		task_notify.reset();
		if let Poll::Ready(t) = future.as_mut().poll(&mut cx) {
			return t;
		}

		// Spin until a waker fires before polling the future again.
		loop {
			if deadline.is_some_and(|deadline| get_timer_ticks() >= deadline) {
				return Err(Errno::Time);
			}

			// run background all tasks, which poll also the network device
			run();

			if task_notify.is_notified() {
				break;
			}

			if backoff.is_completed() {
				// switch to another task
				task_notify.wait(deadline);
				backoff.reset();
				break;
			}

			backoff.snooze();
		}
	}
}
