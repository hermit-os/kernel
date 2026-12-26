#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

unsafe extern "C" {
	fn sys_malloc(size: usize, align: usize) -> *mut u8;
	fn sys_realloc(ptr: *mut u8, size: usize, align: usize, new_size: usize) -> *mut u8;
	fn sys_free(ptr: *mut u8, size: usize, align: usize);
	fn sys_dealloc(ptr: *mut u8, size: usize, align: usize);
}

#[test_case]
fn invalid_realloc() {
	unsafe {
		assert!(sys_realloc(ptr::null_mut(), 8, 8, 16).is_null());

		let ptr = sys_malloc(8, 8);
		assert!(!ptr.is_null());
		assert!(sys_realloc(ptr, 8, 8, 0).is_null());
		assert!(sys_realloc(ptr, 8, 3, 16).is_null());
		assert!(sys_realloc(ptr, 8, 8, usize::MAX).is_null());
		sys_free(ptr, 8, 8);
	}
}

#[test_case]
fn invalid_dealloc() {
	for dealloc in [sys_dealloc, sys_free] {
		unsafe {
			dealloc(ptr::null_mut(), 8, 8);

			let ptr = sys_malloc(8, 8);
			assert!(!ptr.is_null());
			dealloc(ptr, 0, 8);
			dealloc(ptr, 8, 0);
			dealloc(ptr, 8, 3);
			dealloc(ptr, usize::MAX, 8);
			dealloc(ptr, 8, 8);
		}
	}
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
