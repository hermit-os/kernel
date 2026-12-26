#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use hermit::fs::FileAttr;
use hermit::syscalls::{sys_close, sys_fstat, sys_ftruncate, sys_open, sys_read, sys_write};

const O_RDWR: i32 = 0o2;
const O_CREAT: i32 = 0o100;

const ENOSPC: i32 = 28;

fn file_size(fd: i32) -> i64 {
	let mut attr = FileAttr::default();
	assert_eq!(unsafe { sys_fstat(fd, &raw mut attr) }, 0);
	attr.st_size
}

fn write_all(fd: i32, buf: &[u8]) {
	let written = unsafe { sys_write(fd, buf.as_ptr(), buf.len()) };
	assert_eq!(written, isize::try_from(buf.len()).unwrap());
}

/// Growing a file fills the new part with zeros, shrinking cuts it.
#[test_case]
fn ftruncate_grow_and_shrink() {
	let fd = unsafe { sys_open(c"/tmp/truncate_resize".as_ptr(), O_RDWR | O_CREAT, 0o644) };
	assert!(fd >= 0);
	write_all(fd, b"abc");

	assert_eq!(unsafe { sys_ftruncate(fd, 6) }, 0);
	assert_eq!(file_size(fd), 6);
	assert_eq!(unsafe { sys_ftruncate(fd, 2) }, 0);
	assert_eq!(file_size(fd), 2);

	let fd2 = unsafe { sys_open(c"/tmp/truncate_resize".as_ptr(), O_RDWR, 0) };
	assert!(fd2 >= 0);
	let mut buf = [0xffu8; 8];
	assert_eq!(unsafe { sys_read(fd2, buf.as_mut_ptr(), buf.len()) }, 2);
	assert_eq!(&buf[..2], b"ab");

	assert_eq!(sys_close(fd2), 0);
	assert_eq!(sys_close(fd), 0);
}

/// Truncating to a size that cannot be allocated must fail instead of
/// aborting the kernel, and must leave the file unchanged.
#[test_case]
fn ftruncate_huge_size() {
	let fd = unsafe { sys_open(c"/tmp/truncate_huge".as_ptr(), O_RDWR | O_CREAT, 0o644) };
	assert!(fd >= 0);
	write_all(fd, b"abc");

	assert_eq!(unsafe { sys_ftruncate(fd, 1 << 40) }, -ENOSPC);
	assert_eq!(unsafe { sys_ftruncate(fd, usize::MAX) }, -ENOSPC);
	assert_eq!(file_size(fd), 3);

	write_all(fd, b"d");
	assert_eq!(file_size(fd), 4);

	assert_eq!(sys_close(fd), 0);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
