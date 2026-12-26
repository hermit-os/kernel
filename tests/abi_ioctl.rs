#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

use hermit::syscalls::sys_ioctl;

const FIONBIO: i32 = 0x8008_667eu32.cast_signed();

const EFAULT: i32 = 14;
const ENOSYS: i32 = 38;

#[test_case]
fn null_argument() {
	assert_eq!(unsafe { sys_ioctl(1, FIONBIO, ptr::null_mut()) }, -EFAULT);
	assert_eq!(unsafe { sys_ioctl(1, 0, ptr::null_mut()) }, -ENOSYS);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
