#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

use hermit::syscalls::{
	sys_clock_getres, sys_clock_gettime, sys_clock_nanosleep, sys_gettimeofday, sys_nanosleep,
};
use hermit::time::{timespec, timeval};

const CLOCK_REALTIME: i32 = 1;

const EFAULT: i32 = 14;

fn check(ts: *mut timespec) {
	unsafe {
		assert_eq!(sys_clock_gettime(CLOCK_REALTIME, ts), -EFAULT);
		assert_eq!(
			sys_clock_nanosleep(CLOCK_REALTIME, 0, ts, ptr::null_mut()),
			-EFAULT
		);
		assert_eq!(sys_nanosleep(ts, ptr::null_mut()), -EFAULT);
	}
}

#[test_case]
fn null_timespec() {
	check(ptr::null_mut());
	assert_eq!(
		unsafe { sys_clock_getres(CLOCK_REALTIME, ptr::null_mut()) },
		0
	);
	assert_eq!(unsafe { sys_gettimeofday(ptr::null_mut(), 0) }, 0);
}

#[test_case]
fn misaligned_timespec() {
	let mut ts = [timespec::default(); 2];
	let ts = ts.as_mut_ptr().wrapping_byte_add(1);
	check(ts);
	assert_eq!(unsafe { sys_clock_getres(CLOCK_REALTIME, ts) }, -EFAULT);

	let mut tv = [timeval::from_usec(0); 2];
	let tv = tv.as_mut_ptr().wrapping_byte_add(1);
	assert_eq!(unsafe { sys_gettimeofday(tv, 0) }, -EFAULT);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
