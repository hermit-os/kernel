#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ffi::CStr;

use hermit::fs::FileAttr;
use hermit::syscalls::{
	sys_close, sys_fstat, sys_ftruncate, sys_lseek, sys_open, sys_read, sys_truncate, sys_write,
};

const O_RDONLY: i32 = 0o0;
const O_WRONLY: i32 = 0o1;
const O_CREAT: i32 = 0o100;
const O_EXCL: i32 = 0o200;
const O_TRUNC: i32 = 0o1000;
const O_APPEND: i32 = 0o2000;

const SEEK_SET: i32 = 0;

const EBADF: isize = 9;
const EEXIST: i32 = 17;
const EINVAL: i32 = 22;

fn open(path: &CStr, flags: i32) -> i32 {
	unsafe { sys_open(path.as_ptr(), flags, 0o644) }
}

fn read(fd: i32, buf: &mut [u8]) -> isize {
	unsafe { sys_read(fd, buf.as_mut_ptr(), buf.len()) }
}

fn write(fd: i32, buf: &[u8]) -> isize {
	unsafe { sys_write(fd, buf.as_ptr(), buf.len()) }
}

fn file_size(fd: i32) -> i64 {
	let mut attr = FileAttr::default();
	assert_eq!(unsafe { sys_fstat(fd, &raw mut attr) }, 0);
	attr.st_size
}

fn create_with(path: &CStr, data: &[u8]) {
	let fd = open(path, O_WRONLY | O_CREAT);
	assert!(fd >= 0);
	assert_eq!(write(fd, data), isize::try_from(data.len()).unwrap());
	assert_eq!(sys_close(fd), 0);
}

fn assert_contents(path: &CStr, expected: &[u8]) {
	let fd = open(path, O_RDONLY);
	assert!(fd >= 0);
	let mut buf = [0u8; 32];
	let len = read(fd, &mut buf);
	assert_eq!(&buf[..usize::try_from(len).unwrap()], expected);
	assert_eq!(sys_close(fd), 0);
}

#[test_case]
fn read_write_only_fails() {
	let fd = open(c"/tmp/oo_wronly", O_WRONLY | O_CREAT);
	assert!(fd >= 0);
	assert_eq!(write(fd, b"abc"), 3);
	assert_eq!(sys_lseek(fd, 0, SEEK_SET), 0);

	let mut buf = [0u8; 8];
	assert_eq!(read(fd, &mut buf), -EBADF);

	assert_eq!(sys_close(fd), 0);
}

#[test_case]
fn write_read_only_fails() {
	create_with(c"/tmp/oo_rdonly", b"abc");

	let fd = open(c"/tmp/oo_rdonly", O_RDONLY);
	assert!(fd >= 0);
	assert_eq!(write(fd, b"xy"), -EBADF);
	assert_eq!(unsafe { sys_ftruncate(fd, 0) }, -EINVAL);
	assert_eq!(sys_close(fd), 0);

	assert_contents(c"/tmp/oo_rdonly", b"abc");
}

#[test_case]
fn excl_existing_fails() {
	create_with(c"/tmp/oo_excl", b"abc");

	assert_eq!(open(c"/tmp/oo_excl", O_WRONLY | O_CREAT | O_EXCL), -EEXIST);
	assert_contents(c"/tmp/oo_excl", b"abc");
}

#[test_case]
fn trunc_existing() {
	create_with(c"/tmp/oo_trunc", b"abc");

	let fd = open(c"/tmp/oo_trunc", O_WRONLY | O_TRUNC);
	assert!(fd >= 0);
	assert_eq!(file_size(fd), 0);
	assert_eq!(sys_close(fd), 0);
}

#[test_case]
fn append_writes_at_end() {
	create_with(c"/tmp/oo_append", b"abc");

	let fd = open(c"/tmp/oo_append", O_WRONLY | O_APPEND);
	assert!(fd >= 0);
	assert_eq!(write(fd, b"d"), 1);
	assert_eq!(sys_lseek(fd, 0, SEEK_SET), 0);
	assert_eq!(write(fd, b"e"), 1);
	assert_eq!(sys_close(fd), 0);

	assert_contents(c"/tmp/oo_append", b"abcde");
}

#[test_case]
fn truncate_path_keeps_data() {
	create_with(c"/tmp/oo_truncate_path", b"abcdef");

	assert_eq!(
		unsafe { sys_truncate(c"/tmp/oo_truncate_path".as_ptr(), 3) },
		0
	);
	assert_contents(c"/tmp/oo_truncate_path", b"abc");
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
