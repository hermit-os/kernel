use alloc::format;

use log::{debug, info};
use pci_types::{Bar, ConfigRegionAccess, EndpointHeader, MAX_BARS, PciAddress, PciHeader};
use vm_fdt::{FdtWriter, FdtWriterResult};

use crate::arch::pci::{PCI_MAX_BUS_NUMBER, PCI_MAX_DEVICE_NUMBER, PciConfigRegion};

impl super::Fdt {
	pub fn pci(mut self) -> FdtWriterResult<Self> {
		let fdt = &mut self.writer;

		let pci_node = fdt.begin_node("pci")?;
		fdt.property_string("device_type", "pci")?;

		// TODO: Address cells and size cells should be 3 and 2 respectively. 1 and 1 are only used for compatibility with devicetree output tool.
		fdt.property_u32("#address-cells", 0x1)?;
		fdt.property_u32("#size-cells", 0x1)?;

		info!("Scanning PCI Busses 0 to {}", PCI_MAX_BUS_NUMBER - 1);
		let mut dev_cnt = 0;

		// Multifunction devices as well as additional bridges are not scanned.
		// We also limit scanning to the first 32 buses.
		let pci_config = PciConfigRegion::new();
		for bus in 0..PCI_MAX_BUS_NUMBER {
			for device in 0..PCI_MAX_DEVICE_NUMBER {
				let pci_address = PciAddress::new(0, bus, device, 0);
				let header = PciHeader::new(pci_address);

				let (vendor_id, device_id) = header.id(&pci_config);
				if device_id != u16::MAX && vendor_id != u16::MAX {
					let Some(endpoint) = EndpointHeader::from_header(header, &pci_config) else {
						continue;
					};
					let (pin, line) = endpoint.interrupt(&pci_config);

					debug!(
						"Found device ID: {:#x}  vendor ID: {:#x}",
						device_id, vendor_id
					);

					let bars = read_bars(pci_address, &endpoint, &pci_config);

					let pci_dev = PciDevice {
						pci_address,
						vendor_id,
						device_id,
						// An interrupt pin of 0 means the device uses no legacy interrupt.
						interrupts: (pin != 0).then_some(line.into()),
						bars: &bars,
					};
					pci_dev.write_to_fdt(fdt)?;
					dev_cnt += 1;
				}
			}
		}

		fdt.end_node(pci_node)?;

		info!("Found {dev_cnt} PCI devices");

		Ok(self)
	}
}

// Encoding of PCI addresses according to the PCI Bus Binding to IEEE Std 1275-1994
// Revision 2.1 (https://www.devicetree.org/open-firmware/bindings/pci/pci2_1.pdf):
// phys.hi = npt000ss bbbbbbbb dddddfff rrrrrrrr
const PHYS_HI_NON_RELOCATABLE: u32 = 1 << 31;
const PHYS_HI_PREFETCHABLE: u32 = 1 << 30;

#[derive(Debug, Clone, Copy)]
enum AddressSpace {
	Config = 0b00,
	Io = 0b01,
	Mem32 = 0b10,
	Mem64 = 0b11,
}

fn phys_hi(pci_address: PciAddress, space: AddressSpace, register: u8) -> u32 {
	(space as u32) << 24
		| u32::from(pci_address.bus()) << 16
		| u32::from(pci_address.device()) << 11
		| u32::from(pci_address.function()) << 8
		| u32::from(register)
}

/// A BAR, encoded for the `reg` and `assigned-addresses` properties.
#[derive(Debug)]
struct BarEntry {
	/// `phys.hi` without the non-relocatable bit.
	phys_hi: u32,
	address: u64,
	size: u64,
}

impl BarEntry {
	fn reg_cells(&self) -> [u32; 5] {
		[
			self.phys_hi,
			0,
			0,
			(self.size >> 32) as u32,
			self.size as u32,
		]
	}

	fn assigned_address_cells(&self) -> [u32; 5] {
		[
			self.phys_hi | PHYS_HI_NON_RELOCATABLE,
			(self.address >> 32) as u32,
			self.address as u32,
			(self.size >> 32) as u32,
			self.size as u32,
		]
	}
}

fn read_bars(
	pci_address: PciAddress,
	endpoint: &EndpointHeader,
	pci_config: &PciConfigRegion,
) -> [Option<BarEntry>; MAX_BARS] {
	let mut bars = [const { None }; MAX_BARS];
	let mut slot = 0;
	while slot < MAX_BARS as u8 {
		let register = 0x10 + 4 * slot;
		let Some(bar) = endpoint.bar(slot, pci_config) else {
			slot += 1;
			continue;
		};
		debug!("BAR{slot}: {bar:X?}");

		let (space, prefetchable, address, size) = match bar {
			Bar::Io { port } => {
				let size = io_bar_size(pci_address, register, pci_config);
				(AddressSpace::Io, false, port.into(), size)
			}
			Bar::Memory32 {
				address,
				size,
				prefetchable,
			} => (
				AddressSpace::Mem32,
				prefetchable,
				address.into(),
				size.into(),
			),
			Bar::Memory64 {
				address,
				size,
				prefetchable,
			} => (AddressSpace::Mem64, prefetchable, address, size),
		};

		let mut phys_hi = phys_hi(pci_address, space, register);
		if prefetchable {
			phys_hi |= PHYS_HI_PREFETCHABLE;
		}
		bars[slot as usize] = Some(BarEntry {
			phys_hi,
			address,
			size,
		});

		// A 64-bit BAR occupies two slots.
		slot += if matches!(space, AddressSpace::Mem64) {
			2
		} else {
			1
		};
	}
	bars
}

/// Determines the size of an I/O BAR, which `pci_types` does not provide.
fn io_bar_size(pci_address: PciAddress, register: u8, pci_config: &PciConfigRegion) -> u64 {
	let register = u16::from(register);
	let mask = unsafe {
		let original = pci_config.read(pci_address, register);
		pci_config.write(pci_address, register, u32::MAX);
		let mask = pci_config.read(pci_address, register);
		pci_config.write(pci_address, register, original);
		mask & !0b11
	};
	// Devices may hardwire the upper 16 bits to zero, as x86 I/O space is only 64 KiB.
	let mask = if mask & 0xffff_0000 == 0 {
		mask | 0xffff_0000
	} else {
		mask
	};
	u64::from((!mask).wrapping_add(1))
}

#[derive(Debug)]
struct PciDevice<'a> {
	pci_address: PciAddress,
	vendor_id: u16,
	device_id: u16,
	/// Corresponds to the Interrupt Line Register
	interrupts: Option<u32>,
	bars: &'a [Option<BarEntry>],
}
impl<'a> PciDevice<'a> {
	fn write_to_fdt(&self, fdt: &mut FdtWriter) -> FdtWriterResult<()> {
		debug!("writing pci dev {:?} to fdt", self);
		let config_phys_hi = phys_hi(self.pci_address, AddressSpace::Config, 0);
		let mut unit_address = format!("{:x}", self.pci_address.device());
		if self.pci_address.function() != 0 {
			unit_address += &format!(",{:x}", self.pci_address.function());
		}
		let dev_node = fdt.begin_node(&format!(
			"pci{:x},{:x}@{unit_address}",
			self.vendor_id, self.device_id
		))?;

		fdt.property_u32("vendor-id", self.vendor_id.into())?;
		fdt.property_u32("device-id", self.device_id.into())?;
		if let Some(interrupts) = self.interrupts {
			fdt.property_u32("interrupts", interrupts)?;
		}

		// The config space entry plus one entry per BAR.
		const MAX_CELLS: usize = 5 * (1 + MAX_BARS);

		let mut reg = [0; MAX_CELLS];
		reg[0] = config_phys_hi;
		let mut reg_len = 5;
		let mut assigned_addresses = [0; MAX_CELLS];
		let mut assigned_addresses_len = 0;
		for bar in self.bars.iter().filter_map(Option::as_ref) {
			reg[reg_len..reg_len + 5].copy_from_slice(&bar.reg_cells());
			reg_len += 5;
			if bar.address != 0 {
				assigned_addresses[assigned_addresses_len..assigned_addresses_len + 5]
					.copy_from_slice(&bar.assigned_address_cells());
				assigned_addresses_len += 5;
			}
		}

		fdt.property_array_u32("reg", &reg[..reg_len])?;
		if assigned_addresses_len != 0 {
			fdt.property_array_u32(
				"assigned-addresses",
				&assigned_addresses[..assigned_addresses_len],
			)?;
		}

		fdt.end_node(dev_node)?;
		Ok(())
	}
}
