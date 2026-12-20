#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::sync::atomic::{AtomicI32, AtomicU32, Ordering};

use hermit::syscalls::{
	sys_clock_gettime, sys_futex_wait, sys_getpid, sys_set_current_task_priority, sys_spawn2,
	sys_usleep,
};
use hermit::time::timespec;

const CLOCK_MONOTONIC: i32 = 4;
const THREADS: i32 = 4;
const ROUNDS: u32 = 12000;
const SYSCALL_BURST: u32 = 80;

static DONE: AtomicI32 = AtomicI32::new(0);
static FUTEX: [AtomicU32; THREADS as usize] = [const { AtomicU32::new(0) }; THREADS as usize];

fn monotonic_us() -> u64 {
	let mut ts = timespec::default();
	assert_eq!(
		unsafe { sys_clock_gettime(CLOCK_MONOTONIC, &raw mut ts) },
		0
	);
	(ts.tv_sec as u64) * 1_000_000 + (ts.tv_nsec as u64) / 1000
}

/// Each worker arms a short relative futex timeout (which schedules a timer
/// interrupt), then immediately makes a burst of cheap system calls. On
/// x86_64 with the `kernel-stack` feature, every system call used to read the
/// kernel stack pointer from a `RefCell` at entry. A timer interrupt landing in
/// that window rescheduled into `set_current_kernel_stack`, which borrowed the
/// same `RefCell` mutably, panicking with "RefCell already borrowed".
extern "C" fn worker(id: usize) {
	let futex = FUTEX[id].as_ptr();
	for _ in 0..ROUNDS {
		let timeout = timespec {
			tv_sec: 0,
			tv_nsec: 5_000,
		};
		// Value matches, so this blocks until the (relative) timeout fires.
		unsafe { sys_futex_wait(futex, 0, &raw const timeout, 1) };
		for _ in 0..SYSCALL_BURST {
			let _ = sys_getpid();
		}
	}
	DONE.fetch_add(1, Ordering::SeqCst);
}

/// Regression test for the `kernel_stack` `RefCell` double-borrow.
///
/// The test passes if the kernel does not panic while the workers run.
#[test_case]
fn kernel_stack_borrow_race() {
	// Keep the main task below the workers so it never starves them on a
	// single core.
	sys_set_current_task_priority(1);

	for id in 0..THREADS {
		unsafe { sys_spawn2(worker, id as usize, 2, 0x2_0000, -1) };
	}

	let start = monotonic_us();
	while DONE.load(Ordering::SeqCst) != THREADS {
		assert!(
			monotonic_us() - start < 60_000_000,
			"workers did not finish in time"
		);
		sys_usleep(20_000);
	}
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
