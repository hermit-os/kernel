use core::fmt::Debug;

use pci_types::{ConfigRegionAccess, PciAddress, PciHeader};
use x86_64::instructions::port::Port;

use crate::drivers::pci::{PCI_DEVICES, PciDevice};
#[cfg(feature = "hermit-entry")]
use crate::env::{FdtStartInfo, start_info};

const PCI_MAX_BUS_NUMBER: u8 = 32;
const PCI_CONFIG_ADDRESS_ENABLE: u32 = 1 << 31;

const CONFIG_ADDRESS: Port<u32> = Port::new(0xcf8);
const CONFIG_DATA: Port<u32> = Port::new(0xcfc);

#[derive(Debug, Copy, Clone)]
pub enum PciConfigRegion {
	Pci(LegacyPciConfigRegion),
	#[cfg(feature = "acpi")]
	PciE(pcie::McfgConfigRegion),
}

impl ConfigRegionAccess for PciConfigRegion {
	unsafe fn read(&self, address: PciAddress, offset: u16) -> u32 {
		match self {
			PciConfigRegion::Pci(entry) => unsafe { entry.read(address, offset) },
			#[cfg(feature = "acpi")]
			PciConfigRegion::PciE(entry) => unsafe { entry.read(address, offset) },
		}
	}

	unsafe fn write(&self, address: PciAddress, offset: u16, value: u32) {
		match self {
			PciConfigRegion::Pci(entry) => unsafe {
				entry.write(address, offset, value);
			},
			#[cfg(feature = "acpi")]
			PciConfigRegion::PciE(entry) => unsafe {
				entry.write(address, offset, value);
			},
		}
	}
}

#[derive(Debug, Copy, Clone)]
pub(crate) struct LegacyPciConfigRegion;

impl LegacyPciConfigRegion {
	pub const fn new() -> Self {
		Self {}
	}
}

impl ConfigRegionAccess for LegacyPciConfigRegion {
	#[inline]
	unsafe fn read(&self, pci_addr: PciAddress, register: u16) -> u32 {
		let mut config_address = CONFIG_ADDRESS;
		let mut config_data = CONFIG_DATA;

		let address = PCI_CONFIG_ADDRESS_ENABLE
			| (u32::from(pci_addr.bus()) << 16)
			| (u32::from(pci_addr.device()) << 11)
			| (u32::from(pci_addr.function()) << 8)
			| u32::from(register);

		unsafe {
			config_address.write(address);
			config_data.read()
		}
	}

	#[inline]
	unsafe fn write(&self, pci_addr: PciAddress, register: u16, value: u32) {
		let mut config_address = CONFIG_ADDRESS;
		let mut config_data = CONFIG_DATA;

		let address = PCI_CONFIG_ADDRESS_ENABLE
			| (u32::from(pci_addr.bus()) << 16)
			| (u32::from(pci_addr.device()) << 11)
			| (u32::from(pci_addr.function()) << 8)
			| u32::from(register);

		unsafe {
			config_address.write(address);
			config_data.write(value);
		}
	}
}

pub(crate) fn init() {
	#[cfg(feature = "acpi")]
	if pcie::init_pcie() {
		info!("Initialized PCIe");
		return;
	}

	#[cfg(feature = "hermit-entry")]
	if let Some(fdt) = start_info().fdt()
		&& crate::drivers::pci::detect_from_fdt(&fdt)
	{
		info!("Initialized PCI from FDT");
		return;
	}

	// For Hermit, we currently limit scanning to the first 32 buses.
	scan_bus(
		0..PCI_MAX_BUS_NUMBER,
		PciConfigRegion::Pci(LegacyPciConfigRegion::new()),
	);

	info!("Initialized PCI");
}

fn scan_bus(bus_range: impl IntoIterator<Item = u8> + Debug, pci_config: PciConfigRegion) {
	debug!("Scanning PCI buses {bus_range:?}");

	// Hermit only uses PCI for network devices.
	// Therefore, multifunction devices as well as additional bridges are not scanned.
	for bus in bus_range {
		// For Hermit, we currently limit scanning to the first 32 devices.
		const PCI_MAX_DEVICE_NUMBER: u8 = 32;
		for device in 0..PCI_MAX_DEVICE_NUMBER {
			let pci_address = PciAddress::new(0, bus, device, 0);
			let header = PciHeader::new(pci_address);

			let (device_id, vendor_id) = header.id(pci_config);
			if device_id != u16::MAX && vendor_id != u16::MAX {
				let device = PciDevice::new(pci_address, pci_config);
				PCI_DEVICES.with(|pci_devices| pci_devices.unwrap().push(device));
			}
		}
	}
}

#[cfg(feature = "acpi")]
mod pcie {
	use acpi::sdt::mcfg::{Mcfg, McfgEntry};
	use memory_addresses::{PhysAddr, VirtAddr};
	use pci_types::{ConfigRegionAccess, PciAddress};

	use super::{PCI_MAX_BUS_NUMBER, PciConfigRegion};
	use crate::arch::mm::paging::{
		self, LargePageSize, PageTableEntryFlags, PageTableEntryFlagsExt,
	};
	use crate::env;
	use crate::env::StartInfo;
	use crate::mm::device_alloc::DeviceAlloc;

	pub fn init_pcie() -> bool {
		let Some(mcfg) = crate::acpi::find_table::<Mcfg>() else {
			return false;
		};

		let mut found = false;

		for mcfg_entry in mcfg.entries() {
			if !McfgConfigRegion(*mcfg_entry).is_base_address_valid() {
				continue;
			}
			init_pcie_bus(mcfg_entry);
			found = true;
		}

		found
	}

	#[derive(Clone, Copy, Debug)]
	#[repr(transparent)]
	pub struct McfgConfigRegion(McfgEntry);

	impl McfgConfigRegion {
		pub fn pci_config_space_address(
			&self,
			bus_number: u8,
			device: u8,
			function: u8,
		) -> PhysAddr {
			PhysAddr::new(
				self.0.base_address
					+ ((u64::from(bus_number) << 20)
						| ((u64::from(device) & 0x1f) << 15)
						| ((u64::from(function) & 0x7) << 12)),
			)
		}

		/// Verifies that the address provided in the PCI Bus is outside of the physical memory declared in the FDT
		fn is_base_address_valid(&self) -> bool {
			// We go through `pci_config_space_address`, which makes sure the physical addresses are valid
			let pci_start = self.pci_config_space_address(0, 0, 0).as_u64();
			let pci_end = self
				.pci_config_space_address(PCI_MAX_BUS_NUMBER, u8::MAX, u8::MAX)
				.as_u64()
				+ 0x1000;

			for mem_region in env::start_info().memmap() {
				let region_start = u64::try_from(mem_region.phys_addr).unwrap();
				let region_end = region_start + u64::try_from(mem_region.len).unwrap();

				if pci_start < region_end && pci_end > region_start {
					error!(
						"The declared PCI region {pci_start:x}-{pci_end:x} may overlap with physical memory region {region_start:x}-{region_end:x}"
					);
					return false;
				}
			}

			true
		}
	}

	impl ConfigRegionAccess for McfgConfigRegion {
		unsafe fn read(&self, address: PciAddress, offset: u16) -> u32 {
			assert!(address.segment() == self.0.pci_segment_group);
			assert!(address.bus() >= self.0.bus_number_start);
			assert!(address.bus() <= self.0.bus_number_end);

			let phys_addr =
				self.pci_config_space_address(address.bus(), address.device(), address.function())
					+ u64::from(offset);
			let ptr = DeviceAlloc.ptr_from::<u32>(phys_addr);

			unsafe { ptr.read_volatile() }
		}

		unsafe fn write(&self, address: PciAddress, offset: u16, value: u32) {
			assert!(address.segment() == self.0.pci_segment_group);
			assert!(address.bus() >= self.0.bus_number_start);
			assert!(address.bus() <= self.0.bus_number_end);

			let phys_addr =
				self.pci_config_space_address(address.bus(), address.device(), address.function())
					+ u64::from(offset);
			let ptr = DeviceAlloc.ptr_from::<u32>(phys_addr);

			unsafe {
				ptr.write_volatile(value);
			}
		}
	}

	fn init_pcie_bus(bus_entry: &McfgEntry) {
		let phys_addr = PhysAddr::new(bus_entry.base_address);
		let virt_addr = VirtAddr::from_ptr(DeviceAlloc.ptr_from::<()>(phys_addr));
		if paging::virtual_to_physical(virt_addr) != Some(phys_addr) {
			debug!("Mapping PCIe memory");
			let flags = PageTableEntryFlags::device();
			paging::map::<LargePageSize>(
				virt_addr,
				phys_addr,
				usize::from(bus_entry.bus_number_end) + 1,
				flags,
			);
		}

		super::scan_bus(
			bus_entry.bus_number_start..=bus_entry.bus_number_end,
			PciConfigRegion::PciE(McfgConfigRegion(*bus_entry)),
		);
	}
}
