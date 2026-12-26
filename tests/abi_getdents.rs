#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

extern crate alloc;

use alloc::ffi::CString;
use alloc::vec;

use hermit::syscalls::{sys_close, sys_getdents64, sys_open, sys_opendir, sys_posix_getdents};

const O_RDWR: i32 = 0o2;
const O_CREAT: i32 = 0o100;

const EINVAL: i32 = 22;

#[repr(align(8))]
struct Buf([u8; 1024]);

#[test_case]
fn misaligned_buffer() {
	let mut buf = Buf([0; 1024]);
	let ptr = buf.0.as_mut_ptr().wrapping_add(1);

	let fd = unsafe { sys_opendir(c"/".as_ptr()) };
	assert!(fd >= 0);
	assert!(unsafe { sys_getdents64(fd, ptr.cast(), 1000) } > 0);
	assert_eq!(sys_close(fd), 0);

	let fd = unsafe { sys_opendir(c"/".as_ptr()) };
	assert!(fd >= 0);
	assert!(unsafe { sys_posix_getdents(fd, ptr.cast(), 1000, 0) } > 0);
	assert_eq!(sys_close(fd), 0);
}

#[test_case]
fn huge_size() {
	let mut buf = Buf([0; 1024]);
	let ptr = buf.0.as_mut_ptr();

	let fd = unsafe { sys_opendir(c"/".as_ptr()) };
	assert!(fd >= 0);
	assert_eq!(
		unsafe { sys_getdents64(fd, ptr.cast(), usize::MAX) },
		i64::from(-EINVAL)
	);
	assert_eq!(
		unsafe { sys_posix_getdents(fd, ptr.cast(), usize::MAX, 0) },
		isize::try_from(-EINVAL).unwrap()
	);
	assert_eq!(sys_close(fd), 0);
}

/// The length of the entry does not fit into `d_reclen`.
#[test_case]
fn huge_name() {
	let mut path = vec![b'a'; 70_000];
	path[..5].copy_from_slice(b"/tmp/");
	let path = CString::new(path).unwrap();
	let fd = unsafe { sys_open(path.as_ptr(), O_RDWR | O_CREAT, 0o644) };
	if fd < 0 {
		return;
	}
	assert_eq!(sys_close(fd), 0);

	let mut buf = vec![0u64; 20_000];
	let fd = unsafe { sys_opendir(c"/tmp".as_ptr()) };
	assert!(fd >= 0);
	unsafe {
		sys_getdents64(fd, buf.as_mut_ptr().cast(), 160_000);
		sys_posix_getdents(fd, buf.as_mut_ptr().cast(), 160_000, 0);
	}
	assert_eq!(sys_close(fd), 0);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
