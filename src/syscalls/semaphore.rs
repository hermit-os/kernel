use alloc::boxed::Box;

use crate::arch::kernel::systemtime;
use crate::errno::Errno;
use crate::synch::semaphore::Semaphore;
use crate::time::timespec;

#[allow(non_camel_case_types)]
pub type sem_t = *const Semaphore;

/// Create a new, unnamed semaphore.
///
/// This function can be used to get the raw memory location of a semaphore.
///
/// Stores the raw memory location of the new semaphore in parameter `sem`.
/// Returns `0` on success, `-EINVAL` if `sem` is null.
#[hermit_macro::system(errno)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_sem_init(sem: *mut sem_t, pshared: i32, value: u32) -> i32 {
	if sem.is_null() || pshared != 0 {
		return -i32::from(Errno::Inval);
	}

	// Create a new boxed semaphore and return a pointer to the raw memory.
	let boxed_semaphore = Box::new(Semaphore::new(value as isize));
	unsafe {
		*sem = Box::into_raw(boxed_semaphore);
	}
	0
}

/// Destroy and deallocate a semaphore.
///
/// This function can be used to manually deallocate a semaphore via a reference.
///
/// Returns `0` on success, `-EINVAL` if `sem` is null.
#[hermit_macro::system(errno)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_sem_destroy(sem: *mut sem_t) -> i32 {
	if sem.is_null() {
		return -i32::from(Errno::Inval);
	}

	// Consume the pointer to the raw memory into a Box again
	// and drop the Box to free the associated memory.
	unsafe {
		drop(Box::from_raw((*sem).cast_mut()));
	}
	0
}

/// Release a semaphore.
///
/// This function can be used to allow the next blocked waiter to access this semaphore.
/// It will notify the next waiter that `sem` is available.
/// The semaphore is not deallocated after being released.
///
/// Returns `0` on success, or `-EINVAL` if `sem` is null.
#[hermit_macro::system(errno)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_sem_post(sem: *mut sem_t) -> i32 {
	if sem.is_null() {
		return -i32::from(Errno::Inval);
	}

	// Get a reference to the given semaphore and release it.
	let semaphore = unsafe { &**sem };
	semaphore.release();
	0
}

/// Try to acquire a lock on a semaphore.
///
/// This function does not block if the acquire fails.
/// If the acquire fails (i.e. the semaphore's count is already 0), the function returns immediately.
///
/// Returns `0` on lock acquire, `-EINVAL` if `sem` is null, or `-ECANCELED` if the decrement fails.
#[hermit_macro::system(errno)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_sem_trywait(sem: *mut sem_t) -> i32 {
	if sem.is_null() {
		return -i32::from(Errno::Inval);
	}

	// Get a reference to the given semaphore and acquire it in a non-blocking fashion.
	let semaphore = unsafe { &**sem };
	if semaphore.try_acquire() {
		0
	} else {
		-i32::from(Errno::Canceled)
	}
}

/// Try to acquire a lock on a semaphore.
///
/// Blocks until semaphore is acquired or until specified time passed
///
/// Returns `0` on lock acquire, `-EINVAL` if sem is null, or `-ETIME` on timeout.
#[hermit_macro::system(errno)]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_sem_timedwait(sem: *mut sem_t, ts: *const timespec) -> i32 {
	if sem.is_null() {
		return -i32::from(Errno::Inval);
	}

	let semaphore = unsafe { &**sem };

	let Some(ts) = (unsafe { ts.as_ref() }) else {
		semaphore.acquire(None);
		return 0;
	};

	if semaphore.try_acquire() {
		return 0;
	}

	if !(0..1_000_000_000).contains(&ts.tv_nsec) {
		return -i32::from(Errno::Inval);
	}

	// `ts` is an absolute `CLOCK_REALTIME` deadline.
	// Don't call `sys_clock_gettime` here: a nested system call switches to the
	// top of the kernel stack again and overwrites the frames of this call.
	let now = i64::try_from(systemtime::now_micros()).unwrap();
	let timeout = match ts.into_usec() {
		Some(deadline) if deadline <= now => return -i32::from(Errno::Time),
		// Round up, so that we never wake up before the deadline.
		Some(deadline) => Some((deadline - now).unsigned_abs().div_ceil(1000)),
		// The deadline does not fit into an `i64` of microseconds.
		None if ts.tv_sec < 0 => return -i32::from(Errno::Time),
		None => None,
	};

	if semaphore.acquire(timeout) {
		0
	} else {
		-i32::from(Errno::Time)
	}
}
