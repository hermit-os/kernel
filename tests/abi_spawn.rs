#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

use hermit::syscalls::*;

const NORMAL_PRIO: u8 = 2;
const STACK_SIZE: usize = 0x10000;

const EINVAL: i32 = 22;

unsafe extern "C" fn nop(_: usize) {}

unsafe extern "C" fn sleep(_: usize) {
	sys_usleep(100_000);
}

#[test_case]
fn invalid_priority() {
	for prio in [31, 64, 255] {
		unsafe {
			assert_eq!(sys_spawn2(nop, 0, prio, STACK_SIZE, 0), 0);
			assert_eq!(sys_spawn(ptr::null_mut(), nop, 0, prio, 0), -EINVAL);
		}
	}
}

#[test_case]
fn invalid_core() {
	for core in [99, isize::MAX] {
		unsafe {
			assert_eq!(sys_spawn2(nop, 0, NORMAL_PRIO, STACK_SIZE, core), 0);
			assert_eq!(
				sys_spawn(ptr::null_mut(), nop, 0, NORMAL_PRIO, core),
				-EINVAL
			);
		}
	}
}

#[test_case]
fn huge_stack() {
	for stack_size in [1 << 40, isize::MAX as usize, usize::MAX] {
		assert_eq!(unsafe { sys_spawn2(nop, 0, NORMAL_PRIO, stack_size, 0) }, 0);
	}
}

/// After running out of memory, the stacks of finished tasks are usable again.
#[test_case]
fn too_many_stacks() {
	let spawn = || unsafe { sys_spawn2(sleep, 0, NORMAL_PRIO, 8 << 20, 0) };

	let last = (0..1000).map(|_| spawn()).take_while(|id| *id != 0).last();
	assert_eq!(spawn(), 0);

	assert_eq!(sys_join(last.unwrap()), 0);
	sys_usleep(20_000);
	let id = spawn();
	assert_ne!(id, 0);
	assert_eq!(sys_join(id), 0);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
