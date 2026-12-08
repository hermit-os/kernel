#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

use hermit::syscalls::{sys_clock_gettime, sys_clock_nanosleep, sys_nanosleep};
use hermit::time::timespec;

const EINVAL: i32 = 22;

const CLOCK_REALTIME: i32 = 1;
const CLOCK_MONOTONIC: i32 = 4;
const TIMER_ABSTIME: i32 = 4;

fn now(clock_id: i32) -> timespec {
	let mut ts = timespec::default();
	assert_eq!(unsafe { sys_clock_gettime(clock_id, &raw mut ts) }, 0);
	ts
}

fn usec(ts: &timespec) -> i64 {
	ts.tv_sec * 1_000_000 + i64::from(ts.tv_nsec) / 1000
}

/// An absolute deadline that has already passed returns immediately.
#[test_case]
fn clock_nanosleep_abstime_in_the_past() {
	for clock_id in [CLOCK_MONOTONIC, CLOCK_REALTIME] {
		let start = now(CLOCK_MONOTONIC);

		// The current time has passed by the time the call checks it.
		let deadline = now(clock_id);
		let ret = unsafe {
			sys_clock_nanosleep(
				clock_id,
				TIMER_ABSTIME,
				&raw const deadline,
				ptr::null_mut(),
			)
		};
		assert_eq!(ret, 0);

		// The epoch is in the past as well.
		let deadline = timespec::default();
		let ret = unsafe {
			sys_clock_nanosleep(
				clock_id,
				TIMER_ABSTIME,
				&raw const deadline,
				ptr::null_mut(),
			)
		};
		assert_eq!(ret, 0);

		let elapsed = usec(&now(CLOCK_MONOTONIC)) - usec(&start);
		assert!(elapsed < 500_000, "slept for {elapsed} us");
	}
}

/// A short absolute deadline in the future is still honored.
#[test_case]
fn clock_nanosleep_abstime_in_the_future() {
	let start = now(CLOCK_MONOTONIC);
	let mut deadline = start;
	deadline.tv_nsec += 20_000_000;
	if deadline.tv_nsec >= 1_000_000_000 {
		deadline.tv_sec += 1;
		deadline.tv_nsec -= 1_000_000_000;
	}

	let ret = unsafe {
		sys_clock_nanosleep(
			CLOCK_MONOTONIC,
			TIMER_ABSTIME,
			&raw const deadline,
			ptr::null_mut(),
		)
	};
	assert_eq!(ret, 0);
	assert!(usec(&now(CLOCK_MONOTONIC)) >= usec(&deadline));
}

/// A negative `tv_nsec` is invalid.
#[test_case]
fn nanosleep_negative_nsec() {
	let ts = timespec {
		tv_sec: 0,
		tv_nsec: -1,
	};

	assert_eq!(
		unsafe { sys_nanosleep(&raw const ts, ptr::null_mut()) },
		-EINVAL
	);
	assert_eq!(
		unsafe { sys_clock_nanosleep(CLOCK_MONOTONIC, 0, &raw const ts, ptr::null_mut()) },
		-EINVAL
	);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
