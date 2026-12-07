#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use hermit::fs::FileAttr;
use hermit::syscalls::{sys_close, sys_fstat, sys_lseek, sys_open, sys_read, sys_write};

const O_RDWR: i32 = 0o2;
const O_CREAT: i32 = 0o100;

const SEEK_SET: i32 = 0;
const SEEK_CUR: i32 = 1;
const SEEK_END: i32 = 2;

const ENOSPC: isize = 28;

fn file_size(fd: i32) -> i64 {
	let mut attr = FileAttr::default();
	assert_eq!(unsafe { sys_fstat(fd, &raw mut attr) }, 0);
	attr.st_size
}

fn read_all(fd: i32, buf: &mut [u8]) -> isize {
	unsafe { sys_read(fd, buf.as_mut_ptr(), buf.len()) }
}

fn write_all(fd: i32, buf: &[u8]) {
	let written = unsafe { sys_write(fd, buf.as_ptr(), buf.len()) };
	assert_eq!(written, isize::try_from(buf.len()).unwrap());
}

/// Seeking past the end of a file must not change the file size.
#[test_case]
fn lseek_past_eof_keeps_size() {
	let fd = unsafe { sys_open(c"/tmp/lseek_size".as_ptr(), O_RDWR | O_CREAT, 0o644) };
	assert!(fd >= 0);
	write_all(fd, b"abc");

	assert_eq!(sys_lseek(fd, 100, SEEK_SET), 100);
	assert_eq!(file_size(fd), 3);
	assert_eq!(sys_lseek(fd, 10, SEEK_END), 13);
	assert_eq!(file_size(fd), 3);
	assert_eq!(sys_lseek(fd, 5, SEEK_CUR), 18);
	assert_eq!(file_size(fd), 3);

	// Reading at a position past the end returns EOF.
	let mut buf = [0xffu8; 8];
	assert_eq!(read_all(fd, &mut buf), 0);
	assert_eq!(file_size(fd), 3);

	assert_eq!(sys_close(fd), 0);
}

/// Writing after seeking past the end fills the gap with zeros.
#[test_case]
fn lseek_past_eof_then_write_creates_hole() {
	let fd = unsafe { sys_open(c"/tmp/lseek_hole".as_ptr(), O_RDWR | O_CREAT, 0o644) };
	assert!(fd >= 0);
	write_all(fd, b"abc");

	assert_eq!(sys_lseek(fd, 6, SEEK_SET), 6);
	write_all(fd, b"z");
	assert_eq!(file_size(fd), 7);

	assert_eq!(sys_lseek(fd, 0, SEEK_SET), 0);
	let mut buf = [0xffu8; 16];
	assert_eq!(read_all(fd, &mut buf), 7);
	assert_eq!(&buf[..7], b"abc\0\0\0z");

	assert_eq!(sys_close(fd), 0);
}

/// Seeking to a huge offset must not try to allocate memory for it.
#[test_case]
fn lseek_huge_offset() {
	let fd = unsafe { sys_open(c"/tmp/lseek_huge".as_ptr(), O_RDWR | O_CREAT, 0o644) };
	assert!(fd >= 0);
	write_all(fd, b"abc");

	let offset = 1 << 40;
	assert_eq!(sys_lseek(fd, offset, SEEK_SET), offset);
	assert_eq!(file_size(fd), 3);

	let mut buf = [0u8; 8];
	assert_eq!(read_all(fd, &mut buf), 0);

	// A write there cannot be backed by memory and must fail with ENOSPC.
	let written = unsafe { sys_write(fd, b"z".as_ptr(), 1) };
	assert_eq!(written, -ENOSPC);
	assert_eq!(file_size(fd), 3);

	assert_eq!(sys_close(fd), 0);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
