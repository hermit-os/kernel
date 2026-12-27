#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ffi::{CStr, c_char};

use hermit::fs::FileAttr;
use hermit::syscalls::{sys_chdir, sys_close, sys_getcwd, sys_mkdir, sys_open, sys_stat};

const O_RDWR: i32 = 0o2;
const O_CREAT: i32 = 0o100;

fn stat(path: &CStr) -> i32 {
	let mut attr = FileAttr::default();
	unsafe { sys_stat(path.as_ptr(), &raw mut attr) }
}

fn create(path: &CStr) {
	let fd = unsafe { sys_open(path.as_ptr(), O_RDWR | O_CREAT, 0o644) };
	assert!(fd >= 0);
	assert_eq!(sys_close(fd), 0);
}

/// `.`, `..` and repeated slashes in a path name the same file as the plain path.
#[test_case]
fn dot_components_resolve() {
	create(c"/tmp/dot_file");
	assert_eq!(unsafe { sys_mkdir(c"/tmp/dot_dir".as_ptr(), 0o755) }, 0);

	for path in [
		c"dot_file",
		c"./dot_file",
		c"/tmp/./dot_file",
		c"/tmp//dot_file",
		c"/tmp/dot_dir/../dot_file",
		c"dot_dir/../dot_file",
		c"../tmp/dot_file",
	] {
		assert_eq!(stat(path), 0, "stat({path:?})");
	}
}

/// Creating files and directories through `./` puts them into the working directory.
#[test_case]
fn create_through_dot() {
	create(c"./dot_created");
	assert_eq!(stat(c"/tmp/dot_created"), 0);

	assert_eq!(
		unsafe { sys_mkdir(c"./dot_created_dir".as_ptr(), 0o755) },
		0
	);
	assert_eq!(stat(c"/tmp/dot_created_dir"), 0);
}

/// `chdir("..")` moves to the parent directory.
#[test_case]
fn chdir_parent() {
	assert_eq!(unsafe { sys_mkdir(c"/tmp/dot_sub".as_ptr(), 0o755) }, 0);
	assert_eq!(unsafe { sys_chdir(c"dot_sub".as_ptr().cast_mut()) }, 0);
	assert_eq!(unsafe { sys_chdir(c"..".as_ptr().cast_mut()) }, 0);

	let mut buf: [c_char; 64] = [0; 64];
	let ret = unsafe { sys_getcwd(buf.as_mut_ptr(), buf.len()) };
	assert_eq!(unsafe { CStr::from_ptr(ret) }.to_bytes(), b"/tmp");
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
