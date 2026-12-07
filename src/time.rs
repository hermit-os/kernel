use core::time::Duration;

use crate::arch::kernel::systemtime;

#[allow(non_camel_case_types)]
pub type time_t = i64;
#[allow(non_camel_case_types)]
pub type useconds_t = u32;
#[allow(non_camel_case_types)]
pub type suseconds_t = i32;

/// Represent the number of seconds and microseconds since
/// the Epoch (1970-01-01 00:00:00 +0000 (UTC))
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct timeval {
	/// Seconds
	pub tv_sec: time_t,
	/// Microseconds
	pub tv_usec: suseconds_t,
}

impl timeval {
	pub fn from_usec(microseconds: i64) -> Self {
		Self {
			tv_sec: (microseconds / 1_000_000),
			tv_usec: (microseconds % 1_000_000) as i32,
		}
	}

	pub fn into_usec(&self) -> Option<i64> {
		self.tv_sec
			.checked_mul(1_000_000)
			.and_then(|usec| usec.checked_add(self.tv_usec.into()))
	}
}

/// Represent the timer interval in seconds and microseconds
#[derive(Copy, Clone, Debug)]
#[repr(C)]
pub struct itimerval {
	pub it_interval: timeval,
	pub it_value: timeval,
}

/// Represent the number of seconds and nanoseconds since
/// the Epoch (1970-01-01 00:00:00 +0000 (UTC))
#[derive(Copy, Clone, Debug, Default)]
#[repr(C)]
pub struct timespec {
	/// Seconds
	pub tv_sec: time_t,
	/// Nanoseconds
	pub tv_nsec: i32,
}

impl timespec {
	pub fn from_usec(microseconds: i64) -> Self {
		Self {
			tv_sec: (microseconds / 1_000_000),
			tv_nsec: ((microseconds % 1_000_000) * 1000) as i32,
		}
	}

	pub fn into_usec(&self) -> Option<i64> {
		self.tv_sec
			.checked_mul(1_000_000)
			.and_then(|usec| usec.checked_add((self.tv_nsec / 1000).into()))
	}

	/// Converts a non-negative time, such as a sleep duration or a deadline, to
	/// microseconds.
	///
	/// Returns `None` if `tv_sec` is negative or `tv_nsec` is not in
	/// `0..1_000_000_000`. Values too large for a `u64` saturate.
	pub fn to_sleep_usec(&self) -> Option<u64> {
		let sec = u64::try_from(self.tv_sec).ok()?;
		if !(0..1_000_000_000).contains(&self.tv_nsec) {
			return None;
		}
		let nsec = u64::try_from(self.tv_nsec).ok()?;

		Some(sec.saturating_mul(1_000_000).saturating_add(nsec / 1000))
	}
}

#[derive(Copy, Clone, Debug, Default)]
pub struct SystemTime(timespec);

impl SystemTime {
	pub const UNIX_EPOCH: SystemTime = Self(timespec {
		tv_sec: 0,
		tv_nsec: 0,
	});

	/// Returns the system time corresponding to "now".
	pub fn now() -> Self {
		Self(timespec::from_usec(systemtime::now_micros() as i64))
	}

	/// Returns the amount of time elapsed from an earlier point in time.
	pub fn duration_since(&self, earlier: SystemTime) -> Duration {
		Duration::from_micros(
			self.0
				.into_usec()
				.unwrap()
				.checked_sub(earlier.0.into_usec().unwrap())
				.unwrap()
				.try_into()
				.unwrap(),
		)
	}
}

impl From<timespec> for SystemTime {
	fn from(t: timespec) -> Self {
		Self(t)
	}
}

impl From<SystemTime> for timespec {
	fn from(value: SystemTime) -> Self {
		value.0
	}
}
