#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

use hermit::syscalls::*;

const EINVAL: i32 = 22;

fn check(sem: *mut sem_t) {
	unsafe {
		assert_eq!(sys_sem_post(sem), -EINVAL);
		assert_eq!(sys_sem_trywait(sem), -EINVAL);
		assert_eq!(sys_sem_timedwait(sem, ptr::null()), -EINVAL);
		assert_eq!(sys_sem_destroy(sem), -EINVAL);
	}
}

#[test_case]
fn invalid_pointer() {
	let mut sem: [sem_t; 2] = [ptr::null(); 2];
	check(ptr::null_mut());
	check(sem.as_mut_ptr().wrapping_byte_add(1));
}

#[test_case]
fn not_initialized() {
	let mut sem: sem_t = ptr::null();
	check(&raw mut sem);
}

#[test_case]
fn destroyed() {
	let mut sem: sem_t = ptr::null();
	unsafe {
		assert_eq!(sys_sem_init(&raw mut sem, 0, 1), 0);
		assert_eq!(sys_sem_trywait(&raw mut sem), 0);
		assert_eq!(sys_sem_destroy(&raw mut sem), 0);
	}
	check(&raw mut sem);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
