#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ffi::{CStr, c_char};

use hermit::syscalls::sys_getcwd;

const FILL: c_char = 0x55;

/// `getcwd` writes the path and its terminating NUL, and nothing after them.
#[test_case]
fn getcwd_writes_only_the_path() {
	let mut buf = [FILL; 256];
	let ret = unsafe { sys_getcwd(buf.as_mut_ptr(), buf.len()) };
	assert_eq!(ret, buf.as_ptr());

	let cwd = unsafe { CStr::from_ptr(ret) };
	assert_eq!(cwd.to_bytes(), b"/tmp");

	let len = cwd.to_bytes_with_nul().len();
	assert!(buf[len..].iter().all(|&c| c == FILL));
}

/// A buffer that has room for exactly the path and its NUL is enough.
#[test_case]
fn getcwd_exact_size() {
	let mut buf = [FILL; b"/tmp\0".len()];
	let ret = unsafe { sys_getcwd(buf.as_mut_ptr(), buf.len()) };
	assert_eq!(ret, buf.as_ptr());
	assert_eq!(unsafe { CStr::from_ptr(ret) }.to_bytes(), b"/tmp");
}

/// A buffer that is too small fails and is left untouched.
#[test_case]
fn getcwd_too_small() {
	let mut buf = [FILL; b"/tmp".len()];
	let ret = unsafe { sys_getcwd(buf.as_mut_ptr(), buf.len()) };
	assert!(ret.is_null());
	assert!(buf.iter().all(|&c| c == FILL));
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
