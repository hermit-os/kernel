#![no_std]
#![no_main]
#![test_runner(common::test_case_runner)]
#![feature(custom_test_frameworks)]
#![reexport_test_harness_main = "test_main"]

mod common;

/// Interrupt vector of the APIC timer.
///
/// Must match `TIMER_INTERRUPT_NUMBER` in `src/arch/x86_64/kernel/apic.rs`,
/// which integration tests cannot import.
#[cfg(target_arch = "x86_64")]
const TIMER_INTERRUPT_NUMBER: u8 = 123;

/// Arming the one-shot timer does not withdraw an interrupt that an earlier
/// arming has already raised, so a timer interrupt may arrive after its timer
/// has been handled. It finds no timer set and must be ignored.
///
/// Getting the hardware to deliver such an interrupt depends on timing, so
/// this test raises the timer vector with `int` instead: the first `int`
/// handles the timer armed here, and the second finds no timer set. The test
/// runs without a network device, so no other timer source is armed.
#[cfg(target_arch = "x86_64")]
#[test_case]
fn timer_interrupt_without_timer() {
	use core::arch::asm;

	use hermit::scheduler::timer_interrupts::{Source, create_timer_abs};

	unsafe { asm!("cli", options(nomem, nostack)) };
	// The deadline is long past, so the timer is due right away.
	create_timer_abs(Source::Scheduler, 1);
	// Handle the timer.
	unsafe { asm!("int {}", const TIMER_INTERRUPT_NUMBER) };
	// A second interrupt for the same timer finds no timer set.
	unsafe { asm!("int {}", const TIMER_INTERRUPT_NUMBER) };
	unsafe { asm!("sti", options(nomem, nostack)) };
}

/// An interrupt that arrives before any timer is due must leave the timers
/// alone. The scheduler timer is due first, so it has to end the `hlt`. If the
/// early interrupt clears it, only the much later network timer does.
#[cfg(target_arch = "x86_64")]
#[test_case]
fn timer_interrupt_before_deadline() {
	use core::arch::asm;

	use hermit::scheduler::timer_interrupts::{Source, create_timer_abs};

	let start = monotonic_us();

	unsafe { asm!("cli", options(nomem, nostack)) };
	create_timer_abs(Source::Scheduler, start + 50_000);
	create_timer_abs(Source::Network, start + 2_000_000);
	unsafe { asm!("int {}", const TIMER_INTERRUPT_NUMBER) };
	unsafe { asm!("sti", "hlt", options(nomem, nostack)) };

	let elapsed = monotonic_us() - start;
	assert!(elapsed < 1_000_000, "timer fired after {elapsed} us");
}

#[cfg(target_arch = "x86_64")]
fn monotonic_us() -> u64 {
	use hermit::syscalls::sys_clock_gettime;
	use hermit::time::timespec;

	const CLOCK_MONOTONIC: i32 = 4;

	let mut ts = timespec::default();
	assert_eq!(
		unsafe { sys_clock_gettime(CLOCK_MONOTONIC, &raw mut ts) },
		0
	);
	(ts.tv_sec as u64) * 1_000_000 + (ts.tv_nsec as u64) / 1000
}

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
