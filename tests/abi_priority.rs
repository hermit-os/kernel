#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::sync::atomic::AtomicU8;
use core::sync::atomic::Ordering::Relaxed;

use hermit::syscalls::*;

const NORMAL_PRIO: u8 = 2;
const STACK_SIZE: usize = 0x10000;

static PRIO: AtomicU8 = AtomicU8::new(0);

unsafe extern "C" fn report_priority(sleep: usize) {
	if sleep > 0 {
		sys_usleep(50_000);
	}
	PRIO.store(sys_get_priority(), Relaxed);
}

#[test_case]
fn invalid_priority() {
	for prio in [0, 31, 64, 200, 255] {
		sys_set_current_task_priority(prio);
		sys_set_priority(sys_getpid(), prio);
		assert_eq!(sys_get_priority(), NORMAL_PRIO);
	}
}

#[test_case]
fn unknown_task() {
	sys_set_priority(-1, NORMAL_PRIO);
	sys_set_priority(12345, NORMAL_PRIO);
}

#[test_case]
fn blocked_task() {
	let id = unsafe { sys_spawn2(report_priority, 1, NORMAL_PRIO, STACK_SIZE, 0) };
	sys_usleep(20_000);
	sys_set_priority(id, 30);
	assert_eq!(sys_join(id), 0);
	assert_eq!(PRIO.load(Relaxed), 30);
}

#[test_case]
fn change_ready_task_twice() {
	let id = unsafe { sys_spawn2(report_priority, 0, NORMAL_PRIO, STACK_SIZE, 0) };
	sys_set_priority(id, 1);
	sys_set_priority(id, 3);
	assert_eq!(sys_join(id), 0);
	assert_eq!(PRIO.load(Relaxed), 3);
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
