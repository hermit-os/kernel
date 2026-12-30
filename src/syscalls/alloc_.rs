use core::alloc::{GlobalAlloc, Layout};
use core::ptr;

use crate::mm::ALLOCATOR;

/// Interface to allocate memory from system heap
///
/// # Errors
/// Returning a null pointer indicates that either memory is exhausted or
/// `size` and `align` do not meet this allocator's size or alignment constraints.
///
#[hermit_macro::system]
#[unsafe(no_mangle)]
pub extern "C" fn sys_alloc(size: usize, align: usize) -> *mut u8 {
	let layout_res = Layout::from_size_align(size, align);
	if layout_res.is_err() || size == 0 {
		warn!("__sys_alloc called with size {size:#x}, align {align:#x} is an invalid layout!");
		return ptr::null_mut();
	}
	let layout = layout_res.unwrap();
	unsafe { ALLOCATOR.alloc(layout) }
}

#[hermit_macro::system]
#[unsafe(no_mangle)]
pub extern "C" fn sys_alloc_zeroed(size: usize, align: usize) -> *mut u8 {
	let layout_res = Layout::from_size_align(size, align);
	if layout_res.is_err() || size == 0 {
		warn!(
			"__sys_alloc_zeroed called with size {size:#x}, align {align:#x} is an invalid layout!"
		);
		return ptr::null_mut();
	}
	let layout = layout_res.unwrap();
	unsafe { ALLOCATOR.alloc_zeroed(layout) }
}

#[hermit_macro::system]
#[unsafe(no_mangle)]
pub extern "C" fn sys_malloc(size: usize, align: usize) -> *mut u8 {
	let layout_res = Layout::from_size_align(size, align);
	if layout_res.is_err() || size == 0 {
		warn!("__sys_malloc called with size {size:#x}, align {align:#x} is an invalid layout!");
		return ptr::null_mut();
	}
	let layout = layout_res.unwrap();
	unsafe { ALLOCATOR.alloc(layout) }
}

/// Shrink or grow a block of memory to the given `new_size`. The block is described by the given
/// ptr pointer and layout. If this returns a non-null pointer, then ownership of the memory block
/// referenced by ptr has been transferred to this allocator. The memory may or may not have been
/// deallocated, and should be considered unusable (unless of course it was transferred back to the
/// caller again via the return value of this method). The new memory block is allocated with
/// layout, but with the size updated to new_size.
/// If this method returns null, then ownership of the memory block has not been transferred to this
/// allocator, and the contents of the memory block are unaltered.
///
/// # Safety
/// This function is unsafe because undefined behavior can result if the caller does not ensure all
/// of the following:
/// - `ptr` must be currently allocated via this allocator,
/// - `size` and `align` must be the same layout that was used to allocate that block of memory.
/// ToDO: verify if the same values for size and align always lead to the same layout
///
/// # Errors
/// Returns null if the new layout does not meet the size and alignment constraints of the
/// allocator, or if reallocation otherwise fails.
#[hermit_macro::system]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_realloc(
	ptr: *mut u8,
	size: usize,
	align: usize,
	new_size: usize,
) -> *mut u8 {
	let layout = Layout::from_size_align(size, align);
	let new_layout = Layout::from_size_align(new_size, align);
	let (Ok(layout), Ok(_)) = (layout, new_layout) else {
		warn!(
			"__sys_realloc called with ptr {ptr:p}, size {size:#x}, align {align:#x}, new_size {new_size:#x} is an invalid layout!"
		);
		return ptr::null_mut();
	};
	if ptr.is_null() || size == 0 || new_size == 0 {
		warn!(
			"__sys_realloc called with ptr {ptr:p}, size {size:#x}, align {align:#x}, new_size {new_size:#x} is invalid!"
		);
		return ptr::null_mut();
	}

	let new_ptr = unsafe { ALLOCATOR.realloc(ptr, layout, new_size) };

	if new_ptr.is_null() {
		debug!(
			"__sys_realloc failed to resize ptr {ptr:p} with size {size:#x}, align {align:#x}, new_size {new_size:#x} !"
		);
	}
	new_ptr
}

unsafe fn dealloc(ptr: *mut u8, size: usize, align: usize) {
	let Ok(layout) = Layout::from_size_align(size, align) else {
		warn!("Deallocating {ptr:p} with size {size:#x}, align {align:#x} is an invalid layout!");
		return;
	};
	if ptr.is_null() || size == 0 {
		warn!("Deallocating {ptr:p} with size {size:#x}, align {align:#x} is invalid!");
		return;
	}

	unsafe {
		ALLOCATOR.dealloc(ptr, layout);
	}
}

/// Interface to deallocate a memory region from the system heap
///
/// # Safety
/// This function is unsafe because undefined behavior can result if the caller does not ensure all of the following:
/// - ptr must denote a block of memory currently allocated via this allocator,
/// - `size` and `align` must be the same values that were used to allocate that block of memory
/// ToDO: verify if the same values for size and align always lead to the same layout
///
/// # Errors
/// Does nothing if `ptr` is null or if `size` and `align` are not a valid layout.
#[hermit_macro::system]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_dealloc(ptr: *mut u8, size: usize, align: usize) {
	unsafe {
		dealloc(ptr, size, align);
	}
}

#[hermit_macro::system]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sys_free(ptr: *mut u8, size: usize, align: usize) {
	unsafe {
		dealloc(ptr, size, align);
	}
}
