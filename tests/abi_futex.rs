#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

use hermit::syscalls::sys_futex_wait;
use hermit::time::timespec;

const EINVAL: i32 = 22;

#[test_case]
fn misaligned_pointers() {
	let mut futex = [0u32; 2];
	let futex = futex.as_mut_ptr();
	let timeout = [timespec::default(); 2];
	let timeout = timeout.as_ptr().wrapping_byte_add(1);

	unsafe {
		assert_eq!(
			sys_futex_wait(futex.wrapping_byte_add(1), 0, ptr::null(), 0),
			-EINVAL
		);
		assert_eq!(sys_futex_wait(futex, 0, timeout, 0), -EINVAL);
	}
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
