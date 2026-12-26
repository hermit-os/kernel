#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use hermit::syscalls::{sys_close, sys_lseek, sys_open, sys_opendir};

const O_RDWR: i32 = 0o2;
const O_CREAT: i32 = 0o100;

const SEEK_SET: i32 = 0;

const EINVAL: isize = 22;

#[test_case]
fn invalid_whence() {
	let fd = unsafe { sys_open(c"/tmp/abi_lseek".as_ptr(), O_RDWR | O_CREAT, 0o644) };
	assert!(fd >= 0);

	for whence in [i32::MIN, -1, 5, 255, 256, i32::MAX] {
		assert_eq!(sys_lseek(fd, 0, whence), -EINVAL);
	}

	assert_eq!(sys_close(fd), 0);
}

#[test_case]
fn negative_directory_offset() {
	let fd = unsafe { sys_opendir(c"/tmp".as_ptr()) };
	assert!(fd >= 0);
	assert_eq!(sys_lseek(fd, -1, SEEK_SET), -EINVAL);
	assert_eq!(sys_close(fd), 0);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
