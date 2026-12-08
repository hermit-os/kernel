#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

use hermit::syscalls::{
	sem_t, sys_clock_gettime, sys_sem_destroy, sys_sem_init, sys_sem_post, sys_sem_timedwait,
	sys_sem_trywait,
};
use hermit::time::timespec;

const ETIME: i32 = 62;
const CLOCK_REALTIME: i32 = 1;

fn realtime_offset(sec: i64, nsec: i32) -> timespec {
	let mut now = timespec::default();
	assert_eq!(
		unsafe { sys_clock_gettime(CLOCK_REALTIME, &raw mut now) },
		0
	);
	let mut tv_sec = now.tv_sec + sec;
	let mut tv_nsec = now.tv_nsec + nsec;
	if tv_nsec >= 1_000_000_000 {
		tv_sec += 1;
		tv_nsec -= 1_000_000_000;
	} else if tv_nsec < 0 {
		tv_sec -= 1;
		tv_nsec += 1_000_000_000;
	}
	timespec { tv_sec, tv_nsec }
}

fn new_semaphore(value: u32) -> sem_t {
	let mut sem: sem_t = ptr::null();
	assert_eq!(unsafe { sys_sem_init(&raw mut sem, 0, value) }, 0);
	sem
}

/// A deadline in the past must not report success if the semaphore is not available.
#[test_case]
fn sem_timedwait_expired_deadline_unavailable() {
	let mut sem = new_semaphore(0);

	let ts = realtime_offset(-1, 0);
	assert_eq!(
		unsafe { sys_sem_timedwait(&raw mut sem, &raw const ts) },
		-ETIME
	);

	// A deadline less than a millisecond away must not succeed either.
	let ts = realtime_offset(0, 100_000);
	assert_eq!(
		unsafe { sys_sem_timedwait(&raw mut sem, &raw const ts) },
		-ETIME
	);

	assert_eq!(unsafe { sys_sem_destroy(&raw mut sem) }, 0);
}

/// A deadline in the past must still take the semaphore if it is available.
#[test_case]
fn sem_timedwait_expired_deadline_available() {
	let mut sem = new_semaphore(1);

	let ts = realtime_offset(-1, 0);
	assert_eq!(unsafe { sys_sem_timedwait(&raw mut sem, &raw const ts) }, 0);
	// The successful wait decremented the count, so the semaphore is now empty.
	assert_ne!(unsafe { sys_sem_trywait(&raw mut sem) }, 0);

	assert_eq!(unsafe { sys_sem_post(&raw mut sem) }, 0);
	assert_eq!(unsafe { sys_sem_trywait(&raw mut sem) }, 0);

	assert_eq!(unsafe { sys_sem_destroy(&raw mut sem) }, 0);
}

/// A deadline far in the future must not overflow the timeout computation.
#[test_case]
fn sem_timedwait_far_deadline() {
	let mut sem = new_semaphore(1);

	// 100 days ahead: more milliseconds than fit into a u32.
	let ts = realtime_offset(100 * 24 * 60 * 60, 0);
	assert_eq!(unsafe { sys_sem_timedwait(&raw mut sem, &raw const ts) }, 0);
	assert_ne!(unsafe { sys_sem_trywait(&raw mut sem) }, 0);

	assert_eq!(unsafe { sys_sem_destroy(&raw mut sem) }, 0);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
