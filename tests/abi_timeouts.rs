#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

use core::ptr;

use hermit::syscalls::*;
use hermit::time::timespec;

const NORMAL_PRIO: u8 = 2;
const STACK_SIZE: usize = 0x10000;
const FUTEX_RELATIVE_TIMEOUT: u32 = 1;

static FOREVER: timespec = timespec {
	tv_sec: i64::MAX / 1_000_000,
	tv_nsec: 0,
};

unsafe extern "C" fn sleep_forever(call: usize) {
	let mut futex = 0;
	let mut sem = ptr::null();

	unsafe {
		match call {
			0 => sys_usleep(u64::MAX),
			1 => {
				sys_nanosleep(&raw const FOREVER, ptr::null_mut());
			}
			2 => {
				sys_futex_wait(
					&raw mut futex,
					0,
					&raw const FOREVER,
					FUTEX_RELATIVE_TIMEOUT,
				);
			}
			3 => {
				sys_sem_init(&raw mut sem, 0, 0);
				sys_sem_timedwait(&raw mut sem, &raw const FOREVER);
			}
			_ => {
				sys_block_current_task_with_timeout(u64::MAX);
				sys_yield();
			}
		}
	}
	panic!("call {call} returned");
}

#[test_case]
fn huge_timeouts() {
	for call in 0..5 {
		unsafe {
			sys_spawn2(sleep_forever, call, NORMAL_PRIO, STACK_SIZE, 0);
		}
		sys_usleep(20_000);
	}
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
