use core::mem::MaybeUninit;
use core::slice;
use core::sync::atomic::{AtomicBool, Ordering};

use hermit_sync::TicketMutex;

use crate::arch::kernel::processor;
use crate::entropy::{self, Flags};
use crate::errno::Errno;
use crate::{init_buf, io};

static PARK_MILLER_LEHMER_SEED: TicketMutex<u32> = TicketMutex::new(0);
static WARNED_ABOUT_ENTROPY_FALLBACK: AtomicBool = AtomicBool::new(false);
const RAND_MAX: u64 = 0x7fff_ffff;

fn generate_park_miller_lehmer_random_number() -> u32 {
	let mut seed = PARK_MILLER_LEHMER_SEED.lock();
	let random = ((u64::from(*seed) * 48271) % RAND_MAX) as u32;
	*seed = random;
	random
}

unsafe fn read_entropy(buf: *mut u8, len: usize, flags: u32, allow_fallback: bool) -> isize {
	let Some(flags) = Flags::from_bits(flags) else {
		return -i32::from(Errno::Inval) as isize;
	};

	let buf = unsafe {
		// Cap the number of bytes to be read at a time to isize::MAX to uphold
		// the safety guarantees of `from_raw_parts`.
		let len = usize::min(len, isize::MAX as usize);
		slice::from_raw_parts_mut(buf.cast::<MaybeUninit<u8>>(), len)
	};
	let buf = init_buf::init_buf(buf);

	let result = entropy::read(buf, flags);
	if allow_fallback {
		entropy_result_with_fallback(result, buf)
	} else {
		if let Err(err) = &result {
			error!(
				"Cannot supply secure entropy: {err:?}. Configure a hardware RNG or virtio-rng."
			);
		}
		entropy_result(result)
	}
}

fn entropy_result(result: io::Result<usize>) -> isize {
	result.map_or_else(
		|e| isize::try_from(-i32::from(e)).unwrap(),
		|v| v.try_into().unwrap(),
	)
}

fn entropy_result_with_fallback(result: io::Result<usize>, buf: &mut [u8]) -> isize {
	match result {
		Ok(bytes_written) => isize::try_from(bytes_written).unwrap(),
		Err(_) => {
			if !WARNED_ABOUT_ENTROPY_FALLBACK.swap(true, Ordering::Relaxed) {
				warn!(
					"Secure entropy unavailable; falling back to non-cryptographic random data. \
					Configure a hardware RNG or virtio-rng."
				);
			}
			for byte in buf.iter_mut() {
				*byte = (generate_park_miller_lehmer_random_number() & 0xff)
					.try_into()
					.unwrap();
			}
			isize::try_from(buf.len()).unwrap()
		}
	}
}

/// Fill `len` bytes in `buf` with random data, using secure entropy when available.
///
/// If secure entropy is unavailable, this call falls back to a non-cryptographic
/// pseudo-random generator.
///
/// Returns either the number of bytes written to buf (a positive value) or
/// * `-EINVAL` if `flags` contains unknown flags.
#[hermit_macro::system]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_read_entropy(buf: *mut u8, len: usize, flags: u32) -> isize {
	unsafe { read_entropy(buf, len, flags, true) }
}

/// Create a cryptographicly secure 32bit random number with the support of
/// the underlying hardware. If the required hardware isn't available,
/// the function returns `-1`.
#[cfg(not(feature = "newlib"))]
#[hermit_macro::system]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_secure_rand32(value: *mut u32) -> i32 {
	let mut buf = value.cast();
	let mut len = size_of::<u32>();
	while len != 0 {
		let res = unsafe { read_entropy(buf, len, 0, false) };
		if res < 0 {
			return -1;
		}

		buf = unsafe { buf.add(res as usize) };
		len -= res as usize;
	}

	0
}

/// Create a cryptographicly secure 64bit random number with the support of
/// the underlying hardware. If the required hardware isn't available,
/// the function returns -1.
#[cfg(not(feature = "newlib"))]
#[hermit_macro::system]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_secure_rand64(value: *mut u64) -> i32 {
	let mut buf = value.cast();
	let mut len = size_of::<u64>();
	while len != 0 {
		let res = unsafe { read_entropy(buf, len, 0, false) };
		if res < 0 {
			return -1;
		}

		buf = unsafe { buf.add(res as usize) };
		len -= res as usize;
	}

	0
}

/// The function computes a sequence of pseudo-random integers
/// in the range of 0 to RAND_MAX
#[hermit_macro::system]
#[unsafe(no_mangle)]
pub extern "C" fn sys_rand() -> u32 {
	generate_park_miller_lehmer_random_number()
}

/// The function sets its argument as the seed for a new sequence
/// of pseudo-random numbers to be returned by rand()
#[hermit_macro::system]
#[unsafe(no_mangle)]
pub extern "C" fn sys_srand(seed: u32) {
	*(PARK_MILLER_LEHMER_SEED.lock()) = seed;
}

pub(crate) fn init_entropy() {
	let seed: u32 = processor::get_timestamp() as u32;

	*PARK_MILLER_LEHMER_SEED.lock() = seed;
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
	use super::*;

	#[test]
	fn entropy_read_preserves_provider_errors() {
		for error in [Errno::Nosys, Errno::Io] {
			assert_eq!(entropy_result(Err(error)), -i32::from(error) as isize);
		}
	}

	#[test]
	fn entropy_read_returns_bytes_written() {
		assert_eq!(entropy_result(Ok(0)), 0);
		assert_eq!(entropy_result(Ok(32)), 32);
	}

	#[test]
	fn entropy_read_falls_back_when_provider_is_unavailable() {
		let warned_before = WARNED_ABOUT_ENTROPY_FALLBACK.swap(true, Ordering::Relaxed);
		let seed_before = {
			let mut seed = PARK_MILLER_LEHMER_SEED.lock();
			let seed_before = *seed;
			*seed = 1;
			seed_before
		};
		let mut buf = [u8::MAX; 8];

		let result = entropy_result_with_fallback(Err(Errno::Nosys), &mut buf);
		*PARK_MILLER_LEHMER_SEED.lock() = seed_before;
		WARNED_ABOUT_ENTROPY_FALLBACK.store(warned_before, Ordering::Relaxed);

		assert_eq!(result, 8);
		assert_ne!(buf, [u8::MAX; 8]);
	}
}
