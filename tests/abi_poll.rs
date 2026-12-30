#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

use hermit::fd::PollFd;
use hermit::syscalls::sys_poll;

const EFAULT: i32 = 14;
const EINVAL: i32 = 22;

#[test_case]
fn invalid_fds() {
	let mut fds = [PollFd::default(); 2];

	unsafe {
		assert_eq!(sys_poll(ptr::null_mut(), 0, 1), 0);
		assert_eq!(sys_poll(ptr::null_mut(), 1, 1), -EFAULT);
		assert_eq!(sys_poll(fds.as_mut_ptr(), usize::MAX, 1), -EINVAL);
		assert_eq!(
			sys_poll(fds.as_mut_ptr().wrapping_byte_add(1), 1, 1),
			-EFAULT
		);
	}
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
