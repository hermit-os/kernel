// `memcpy` and `memset` for the kernel, which replace the weak and word-wise versions of
// `compiler_builtins`. All accesses are naturally aligned, because the kernel
// target requires strict alignment.
//
// Buffers with the same alignment are copied with `ldp`/`stp` in blocks of 64 bytes.
// Otherwise, aligned words of the source are combined with shifts.

/// Shift instructions for the source word at the lower and at the higher address,
/// which depend on the byte order.
#[cfg(target_endian = "little")]
macro_rules! shift {
	(lower) => {
		"lsr"
	};
	(higher) => {
		"lsl"
	};
}

#[cfg(target_endian = "big")]
macro_rules! shift {
	(lower) => {
		"lsl"
	};
	(higher) => {
		"lsr"
	};
}

/// Symbol names, which are prefixed in unit tests to avoid conflicts with the host libc.
#[cfg(target_os = "none")]
macro_rules! symbol {
	($name:ident) => {
		stringify!($name)
	};
}

#[cfg(not(target_os = "none"))]
macro_rules! symbol {
	($name:ident) => {
		concat!("hermit_", stringify!($name))
	};
}

core::arch::global_asm!(
	concat!(".section .text.", symbol!(memcpy), ",\"ax\",@progbits"),
	concat!(".global ", symbol!(memcpy)),
	concat!(".type ", symbol!(memcpy), ",@function"),
	".p2align 4",
	concat!(symbol!(memcpy), ":"),
	"	mov x3, x0",
	"	cmp x2, #16",
	"	b.lo 7f",
	// align the destination to 8 bytes
	"1:",
	"	tst x3, #7",
	"	b.eq 2f",
	"	ldrb w4, [x1], #1",
	"	strb w4, [x3], #1",
	"	sub x2, x2, #1",
	"	b 1b",
	"2:",
	"	ands x5, x1, #7",
	"	b.ne 5f",
	"	cmp x2, #64",
	"	b.lo 4f",
	"3:",
	"	ldp x4, x5, [x1]",
	"	ldp x6, x7, [x1, #16]",
	"	ldp x8, x9, [x1, #32]",
	"	ldp x10, x11, [x1, #48]",
	"	add x1, x1, #64",
	"	sub x2, x2, #64",
	"	stp x4, x5, [x3]",
	"	stp x6, x7, [x3, #16]",
	"	stp x8, x9, [x3, #32]",
	"	stp x10, x11, [x3, #48]",
	"	add x3, x3, #64",
	"	cmp x2, #64",
	"	b.hs 3b",
	"4:",
	"	cmp x2, #8",
	"	b.lo 7f",
	"	ldr x4, [x1], #8",
	"	str x4, [x3], #8",
	"	sub x2, x2, #8",
	"	b 4b",
	// source is misaligned by x5 bytes: shift aligned source words
	"5:",
	"	lsl x6, x5, #3",
	"	mov x7, #64",
	"	sub x7, x7, x6",
	"	sub x8, x1, x5",
	"	ldr x9, [x8], #8",
	"	cmp x2, #8",
	"	b.lo 7f",
	"6:",
	"	ldr x10, [x8], #8",
	concat!("	", shift!(lower), " x11, x9, x6"),
	concat!("	", shift!(higher), " x12, x10, x7"),
	"	orr x11, x11, x12",
	"	str x11, [x3], #8",
	"	mov x9, x10",
	"	add x1, x1, #8",
	"	sub x2, x2, #8",
	"	cmp x2, #8",
	"	b.hs 6b",
	"7:",
	"	cbz x2, 9f",
	"8:",
	"	ldrb w4, [x1], #1",
	"	strb w4, [x3], #1",
	"	subs x2, x2, #1",
	"	b.ne 8b",
	"9:",
	"	ret",
	concat!(".size ", symbol!(memcpy), ", . - ", symbol!(memcpy)),
	".text",
);

// `memset` for the kernel, which stores aligned words in blocks of 64 bytes.
core::arch::global_asm!(
	concat!(".section .text.", symbol!(memset), ",\"ax\",@progbits"),
	concat!(".global ", symbol!(memset)),
	concat!(".type ", symbol!(memset), ",@function"),
	".p2align 4",
	concat!(symbol!(memset), ":"),
	"	mov x3, x0",
	"	and x1, x1, #0xff",
	"	orr x1, x1, x1, lsl #8",
	"	orr x1, x1, x1, lsl #16",
	"	orr x1, x1, x1, lsl #32",
	"	cmp x2, #16",
	"	b.lo 4f",
	// align the destination to 8 bytes
	"1:",
	"	tst x3, #7",
	"	b.eq 2f",
	"	strb w1, [x3], #1",
	"	sub x2, x2, #1",
	"	b 1b",
	"2:",
	"	cmp x2, #64",
	"	b.lo 3f",
	"	stp x1, x1, [x3]",
	"	stp x1, x1, [x3, #16]",
	"	stp x1, x1, [x3, #32]",
	"	stp x1, x1, [x3, #48]",
	"	add x3, x3, #64",
	"	sub x2, x2, #64",
	"	b 2b",
	"3:",
	"	cmp x2, #8",
	"	b.lo 4f",
	"	str x1, [x3], #8",
	"	sub x2, x2, #8",
	"	b 3b",
	"4:",
	"	cbz x2, 6f",
	"5:",
	"	strb w1, [x3], #1",
	"	subs x2, x2, #1",
	"	b.ne 5b",
	"6:",
	"	ret",
	concat!(".size ", symbol!(memset), ", . - ", symbol!(memset)),
	".text",
);

#[cfg(all(test, not(target_os = "none")))]
mod tests {
	const GUARD: usize = 16;
	const MAX_LEN: usize = 300;
	const N: usize = MAX_LEN + 2 * GUARD + 8;

	#[repr(align(64))]
	struct Buf([u8; N]);

	unsafe extern "C" {
		fn hermit_memcpy(dest: *mut u8, src: *const u8, n: usize) -> *mut u8;
		fn hermit_memset(dest: *mut u8, c: i32, n: usize) -> *mut u8;
	}

	#[test]
	fn memcpy_sweep() {
		let mut src = Buf([0; N]);
		for (i, b) in src.0.iter_mut().enumerate() {
			*b = (i * 7 + 1) as u8;
		}
		for src_off in 0..8 {
			for dst_off in 0..8 {
				for len in 0..MAX_LEN {
					let mut dst = Buf([0xaa; N]);
					let s = &src.0[GUARD + src_off..];
					let d = GUARD + dst_off;
					let dst_ptr = unsafe { dst.0.as_mut_ptr().add(d) };
					let ret = unsafe { hermit_memcpy(dst_ptr, s.as_ptr(), len) };
					assert_eq!(ret, dst_ptr);
					assert!(dst.0[..d].iter().all(|&b| b == 0xaa));
					assert_eq!(&dst.0[d..d + len], &s[..len]);
					assert!(dst.0[d + len..].iter().all(|&b| b == 0xaa));
				}
			}
		}
	}

	#[test]
	fn memset_sweep() {
		for dst_off in 0..8 {
			for len in 0..MAX_LEN {
				let mut dst = Buf([0xaa; N]);
				let d = GUARD + dst_off;
				let dst_ptr = unsafe { dst.0.as_mut_ptr().add(d) };
				// upper bits must be ignored
				let ret = unsafe { hermit_memset(dst_ptr, 0x1_5c, len) };
				assert_eq!(ret, dst_ptr);
				assert!(dst.0[..d].iter().all(|&b| b == 0xaa));
				assert!(dst.0[d..d + len].iter().all(|&b| b == 0x5c));
				assert!(dst.0[d + len..].iter().all(|&b| b == 0xaa));
			}
		}
	}
}
