#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

use hermit::fs::FileAttr;
use hermit::syscalls::{sys_fstat, sys_lstat, sys_stat};

const EFAULT: i32 = 14;

fn check(stat: *mut FileAttr) {
	unsafe {
		assert_eq!(sys_stat(c"/tmp".as_ptr(), stat), -EFAULT);
		assert_eq!(sys_lstat(c"/tmp".as_ptr(), stat), -EFAULT);
		assert_eq!(sys_fstat(1, stat), -EFAULT);
	}
}

#[test_case]
fn null_stat() {
	check(ptr::null_mut());
}

#[test_case]
fn misaligned_stat() {
	let mut attrs = [FileAttr::default(); 2];
	check(attrs.as_mut_ptr().wrapping_byte_add(1));
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
