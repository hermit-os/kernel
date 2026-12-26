#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

extern crate alloc;

mod common;

use alloc::ffi::CString;
use alloc::vec;
use core::ffi::c_char;
use core::ptr;

use hermit::fs::FileAttr;
use hermit::syscalls::*;

const EFAULT: i32 = 14;
const EINVAL: i32 = 22;
const ENAMETOOLONG: i32 = 36;
const AT_FDCWD: i32 = -100;

fn check(path: *const c_char, errno: i32) {
	let mut attr = FileAttr::default();
	let mut buf = [0u8; 8];

	unsafe {
		assert_eq!(sys_rename(path, path), -errno);
		assert_eq!(sys_link(path, path), -errno);
		assert_eq!(sys_symlink(path, path), -errno);
		assert_eq!(
			sys_readlink(path, buf.as_mut_ptr(), buf.len()),
			isize::try_from(-errno).unwrap()
		);
		assert_eq!(sys_unlink(path), -errno);
		assert_eq!(sys_mkdir(path, 0o777), -errno);
		assert_eq!(sys_rmdir(path), -errno);
		assert_eq!(sys_stat(path, &raw mut attr), -errno);
		assert_eq!(sys_lstat(path, &raw mut attr), -errno);
		assert_eq!(sys_opendir(path), -errno);
		assert_eq!(sys_open(path, 0, 0), -errno);
		assert_eq!(sys_chdir(path.cast_mut()), -errno);
		assert_eq!(sys_truncate(path, 0), -errno);
		assert_eq!(sys_access(path, 0), -errno);
		assert_eq!(sys_faccessat(AT_FDCWD, path, 0, 0), -errno);
	}
}

#[test_case]
fn null_path() {
	check(ptr::null(), EFAULT);
}

#[test_case]
fn path_is_not_utf8() {
	check(c"/tmp/\xff".as_ptr(), EINVAL);
}

#[test_case]
fn path_is_too_long() {
	let path = CString::new(vec![b'a'; 4096]).unwrap();
	check(path.as_ptr(), ENAMETOOLONG);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
