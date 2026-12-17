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

#[unsafe(no_mangle)]
extern "C" fn runtime_entry(_argc: i32, _argv: *const *const u8, _env: *const *const u8) -> ! {
	test_main();
	common::exit(false)
}
