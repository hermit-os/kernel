use core::mem;

use crate::arch::kernel::core_local::core_scheduler;
use crate::arch::kernel::set_oneshot_timer;
#[cfg(feature = "net")]
use crate::executor::network::wake_network_waker;

/// A possible timer interrupt source (i.e. reason the timer interrupt was set
/// up).
#[derive(Debug, PartialEq, Eq)]
pub enum Source {
	Network,
	Scheduler,
	/// Preemptive time-slice timer (round-robin between equally prioritized,
	/// ready tasks). Only armed with the `preemptive` feature and when there is
	/// contention.
	#[cfg(feature = "preemptive")]
	Preemption,
}

/// A slot in the timer list. Each source is represented once. This is so that
/// we can have multiple timers at the same time with only one hardware timer.
#[derive(Debug)]
pub struct Slot {
	/// Timer source.
	source: Source,
	/// Point in time at which to wake up (in microsecond precision).
	/// A value of [`u64::MAX`] means the timer is not set.
	/// This is done to allow easy sorting by the wakeup time in ascending order.
	wakeup_time: u64,
}

#[cfg(feature = "preemptive")]
const NUMBER_OF_SLOTS: usize = 3;

#[cfg(not(feature = "preemptive"))]
const NUMBER_OF_SLOTS: usize = 2;

// List of timers with one entry for every possible source.
#[derive(Debug)]
pub struct TimerList([Slot; NUMBER_OF_SLOTS]);

impl TimerList {
	pub fn new() -> Self {
		Self([
			Slot {
				source: Source::Network,
				wakeup_time: u64::MAX,
			},
			Slot {
				source: Source::Scheduler,
				wakeup_time: u64::MAX,
			},
			#[cfg(feature = "preemptive")]
			Slot {
				source: Source::Preemption,
				wakeup_time: u64::MAX,
			},
		])
	}

	/// Mutably get the slot for a source.
	pub fn slot_by_source_mut(&mut self, source: Source) -> &mut Slot {
		// Cannot panic: There's more than one slot
		self.0
			.iter_mut()
			.find(|slot| slot.source == source)
			.unwrap()
	}

	// Find and get the next timer to fire (may return one that is not currently set if none are set).
	pub fn next_timer(&self) -> &Slot {
		// Cannot panic: There's more than 1 slot
		self.0
			.iter()
			.min_by(|a, b| a.wakeup_time.cmp(&b.wakeup_time))
			.unwrap()
	}

	/// Find and mutably get the next timer to fire (may return one that is not currently set if none are set).
	pub fn next_timer_mut(&mut self) -> &mut Slot {
		// Cannot panic: There's more than 1 slot
		self.0
			.iter_mut()
			.min_by(|a, b| a.wakeup_time.cmp(&b.wakeup_time))
			.unwrap()
	}

	/// Adjust all wakeup times by a specific offset.
	pub fn adjust_by(&mut self, offset: u64) {
		for timer in self.0.iter_mut() {
			if timer.wakeup_time != u64::MAX {
				timer.wakeup_time -= offset;
			}
		}
	}
}

impl Default for TimerList {
	fn default() -> Self {
		Self::new()
	}
}

/// Create a new timer, overriding any previous timer for the source.
#[cfg(feature = "net")]
#[inline]
pub fn create_timer(source: Source, wakeup_micros: u64) {
	create_timer_abs(
		source,
		// get_timer_ticks should always return a nonzero value
		crate::arch::kernel::processor::get_timer_ticks() + wakeup_micros,
	);
}

/// Crete a new timer, but with an absolute wakeup time.
pub fn create_timer_abs(source: Source, wakeup_time: u64) {
	let timers = &mut core_scheduler().timers;

	// Cannot panic: Our timer list has an entry for every possible source
	let previous_entry = timers.slot_by_source_mut(source);

	// Overwrite the wakeup time
	previous_entry.wakeup_time = previous_entry.wakeup_time.min(wakeup_time);

	// If this timer is the one closest in the future, set the real timer to it
	if timers.next_timer().wakeup_time == wakeup_time {
		set_oneshot_timer(Some(wakeup_time));
	}
}

/// Clears the timer slot for the currently active timer and sets the next timer or disables it if no timer is pending.
pub fn clear_active_and_set_next() {
	let timers = &mut core_scheduler().timers;

	let lowest_timer = timers.next_timer_mut();

	// Arming the one-shot timer does not withdraw an interrupt that an earlier
	// arming has already raised, so a timer interrupt may find no timer set.
	if lowest_timer.wakeup_time == u64::MAX {
		return;
	}

	// Handle the timer interrupt
	match lowest_timer.source {
		#[cfg(feature = "net")]
		Source::Network => wake_network_waker(),
		_ => {} // no-op, we always poll after a timer interrupt
	}

	trace!("Cleared active timer {lowest_timer:?}");

	let prev_wakeup_time = mem::replace(&mut lowest_timer.wakeup_time, u64::MAX);

	// We may receive a timer interrupt earlier than expected
	// This appears to only be the case in QEMU, it seems like timer ticks
	// do not advance linearly there?
	// Either way, this means that QEMU *thinks* the time has passed, so it
	// probably has and knows better than we do.
	// We can cheat a bit and adjust all timers slightly based on this
	let timer_ticks = crate::arch::kernel::processor::get_timer_ticks();
	if prev_wakeup_time > timer_ticks {
		let offset = prev_wakeup_time - timer_ticks;
		timers.adjust_by(offset);
	}

	let new_lowest_timer = timers.next_timer().wakeup_time;

	if new_lowest_timer == u64::MAX {
		set_oneshot_timer(None);
	} else {
		set_oneshot_timer(Some(new_lowest_timer));
	}
}
