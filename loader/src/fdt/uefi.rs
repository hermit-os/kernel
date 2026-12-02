use core::fmt;
use core::fmt::Write;

use log::info;
use uefi::boot::{MemoryDescriptor, MemoryType, PAGE_SIZE};
use uefi::mem::memory_map::{MemoryMap, MemoryMapMut};
use vm_fdt::FdtWriterResult;

impl super::Fdt {
	pub fn memory_map(mut self, memory_map: &mut impl MemoryMapMut) -> FdtWriterResult<Self> {
		memory_map.sort();
		info!("Memory map:\n{}", memory_map.display());

		let entries = memory_map
			.entries()
			.filter(|entry| entry.ty == MemoryType::CONVENTIONAL);

		for entry in entries {
			self = self
				.memory(entry.phys_start..entry.phys_start + entry.page_count * PAGE_SIZE as u64)?;
		}

		Ok(self)
	}
}

trait MemoryMapExt: MemoryMap {
	fn display(&self) -> MemoryMapDisplay<'_, Self> {
		MemoryMapDisplay { inner: self }
	}
}

impl<T> MemoryMapExt for T where T: MemoryMap {}

struct MemoryMapDisplay<'a, T: ?Sized> {
	inner: &'a T,
}

impl<T> fmt::Display for MemoryMapDisplay<'_, T>
where
	T: MemoryMap,
{
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		let mut has_fields = false;

		for desc in self.inner.entries() {
			if has_fields {
				f.write_char('\n')?;
			}
			write!(f, "{}", desc.display())?;

			has_fields = true;
		}
		Ok(())
	}
}

trait MemoryDescriptorExt {
	fn display(&self) -> MemoryDescriptorDisplay<'_>;
}

impl MemoryDescriptorExt for MemoryDescriptor {
	fn display(&self) -> MemoryDescriptorDisplay<'_> {
		MemoryDescriptorDisplay { inner: self }
	}
}

struct MemoryDescriptorDisplay<'a> {
	inner: &'a MemoryDescriptor,
}

impl fmt::Display for MemoryDescriptorDisplay<'_> {
	fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
		write!(
			f,
			"start: {:#12x}, pages: {:#8x}, type: {:?}",
			self.inner.phys_start, self.inner.page_count, self.inner.ty
		)
	}
}
