#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use hermit::syscalls::{sys_close, sys_dup2};

const EBADF: i32 = 9;

#[test_case]
fn negative_fd() {
	assert_eq!(sys_dup2(1, -5), -EBADF);
	assert_eq!(sys_close(-5), -EBADF);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
