#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

use hermit::syscalls::{sys_close, sys_lseek, sys_open, sys_read, sys_write};

const O_RDWR: i32 = 0o2;
const O_CREAT: i32 = 0o100;

const SEEK_SET: i32 = 0;

const EFAULT: isize = 14;
const EINVAL: isize = 22;

#[test_case]
fn invalid_buffers() {
	let mut buf = [0u8; 4];
	let fd = unsafe { sys_open(c"/tmp/abi_buffers".as_ptr(), O_RDWR | O_CREAT, 0o644) };
	assert!(fd >= 0);

	unsafe {
		assert_eq!(sys_write(fd, b"abcd".as_ptr(), 4), 4);
		assert_eq!(sys_lseek(fd, 0, SEEK_SET), 0);

		assert_eq!(sys_read(fd, ptr::null_mut(), 0), 0);
		assert_eq!(sys_read(fd, ptr::null_mut(), 4), -EFAULT);
		assert_eq!(sys_read(fd, buf.as_mut_ptr(), usize::MAX), -EINVAL);

		assert_eq!(sys_write(fd, ptr::null(), 0), 0);
		assert_eq!(sys_write(fd, ptr::null(), 4), -EFAULT);
		assert_eq!(sys_write(fd, buf.as_ptr(), usize::MAX), -EINVAL);

		assert_eq!(sys_read(fd, buf.as_mut_ptr(), 4), 4);
	}
	assert_eq!(&buf, b"abcd");

	assert_eq!(sys_close(fd), 0);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
