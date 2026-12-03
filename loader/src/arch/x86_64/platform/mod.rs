#[cfg(all(feature = "linux", feature = "multiboot", not(rust_analyzer)))]
compile_error!("The features `linux` and `multiboot` are mutually exclusive");

#[cfg(all(
	target_os = "none",
	not(any(feature = "linux", feature = "multiboot")),
	not(rust_analyzer)
))]
compile_error!("Either the `linux` or the `multiboot` feature must be enabled");

#[cfg(feature = "linux")]
mod linux;
#[cfg(feature = "linux")]
pub use self::linux::*;

#[cfg(feature = "multiboot")]
mod multiboot;
#[cfg(feature = "multiboot")]
pub use self::multiboot::*;
