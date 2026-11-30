use clap::ValueEnum;
use xshell::{Shell, cmd};

/// Loader target (architecture and boot protocol).
#[derive(ValueEnum, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
	#[value(name = "x86_64-linux")]
	X86_64Linux,
	#[value(name = "x86_64-multiboot")]
	X86_64Multiboot,
	#[value(name = "x86_64-uefi")]
	X86_64Uefi,
	#[value(name = "aarch64-elf")]
	Aarch64Elf,
	#[value(name = "aarch64-linux")]
	Aarch64Linux,
	#[value(name = "aarch64_be-elf")]
	Aarch64BeElf,
	#[value(name = "riscv64-sbi")]
	Riscv64Sbi,
}

impl Target {
	pub fn install(&self) -> xshell::Result<()> {
		let sh = Shell::new()?;

		if self.tier() <= 2 {
			let triple = self.triple();
			cmd!(sh, "rustup target add {triple}").run()?;
		}

		if matches!(self, Self::X86_64Multiboot | Self::Aarch64Linux) {
			cmd!(sh, "rustup component add llvm-tools-preview").run()?;
		}

		Ok(())
	}

	#[cfg(feature = "ci")]
	pub fn arch(&self) -> &'static str {
		match self {
			Self::X86_64Linux | Self::X86_64Multiboot | Self::X86_64Uefi => "x86_64",
			Self::Aarch64Elf | Self::Aarch64Linux => "aarch64",
			Self::Aarch64BeElf => "aarch64_be",
			Self::Riscv64Sbi => "riscv64",
		}
	}

	pub fn triple(&self) -> &'static str {
		match self {
			Self::X86_64Linux | Self::X86_64Multiboot => "x86_64-unknown-none",
			Self::X86_64Uefi => "x86_64-unknown-uefi",
			Self::Aarch64Elf | Self::Aarch64Linux => "aarch64-unknown-none-softfloat",
			Self::Aarch64BeElf => "aarch64_be-unknown-none-softfloat",
			Self::Riscv64Sbi => "riscv64imac-unknown-none-elf",
		}
	}

	pub fn tier(&self) -> u8 {
		match self {
			Self::Aarch64BeElf => 3,
			_ => 2,
		}
	}

	pub fn cargo_args(&self) -> &'static [&'static str] {
		match self {
			Self::X86_64Linux | Self::X86_64Multiboot => &["--target=x86_64-unknown-none"],
			Self::X86_64Uefi => &["--target=x86_64-unknown-uefi"],
			Self::Aarch64Elf | Self::Aarch64Linux => &["--target=aarch64-unknown-none-softfloat"],
			Self::Aarch64BeElf => &[
				"--target=aarch64_be-unknown-none-softfloat",
				"-Zbuild-std=core,alloc,panic_abort",
			],
			Self::Riscv64Sbi => &["--target=riscv64imac-unknown-none-elf"],
		}
	}

	pub fn rustflags(&self) -> &'static [&'static str] {
		match self {
			Self::Aarch64Elf | Self::Aarch64BeElf => &[
				"-Crelocation-model=static",
				"-Clink-arg=--image-base=0x40400000",
			],
			Self::Riscv64Sbi => &[
				"-Crelocation-model=static",
				"-Clink-arg=--image-base=0x801ff000",
				"-Clink-arg=--section-start=.init=0x80200000",
			],
			Self::X86_64Linux | Self::X86_64Multiboot | Self::Aarch64Linux => {
				&["-Crelocation-model=static"]
			}
			Self::X86_64Uefi => &[],
		}
	}

	pub fn feature_flags(&self) -> &'static [&'static str] {
		match self {
			Self::X86_64Linux | Self::X86_64Multiboot => &["--features=x86_64-multiboot"],
			Self::Aarch64Elf | Self::Aarch64BeElf => &["--features=elf"],
			Self::Aarch64Linux => &["--features=linux"],
			Self::Riscv64Sbi => &["--features=sbi"],
			Self::X86_64Uefi => &[],
		}
	}

	pub fn image_name(&self) -> &'static str {
		match self {
			Self::X86_64Uefi => "hermit-loader.efi",
			_ => "hermit-loader",
		}
	}

	pub fn dist_name(&self) -> &'static str {
		match self {
			Self::X86_64Linux => "hermit-loader-x86_64-linux",
			Self::X86_64Multiboot => "hermit-loader-x86_64-multiboot",
			Self::X86_64Uefi => "hermit-loader-x86_64.efi",
			Self::Aarch64Elf => "hermit-loader-aarch64-elf",
			Self::Aarch64Linux => "hermit-loader-aarch64-linux",
			Self::Aarch64BeElf => "hermit-loader-aarch64_be-elf",
			Self::Riscv64Sbi => "hermit-loader-riscv64-sbi",
		}
	}

	#[cfg(feature = "ci")]
	pub fn qemu(&self) -> &'static str {
		match self {
			Self::X86_64Linux | Self::X86_64Multiboot | Self::X86_64Uefi => "x86_64",
			Self::Aarch64Elf | Self::Aarch64Linux | Self::Aarch64BeElf => "aarch64",
			Self::Riscv64Sbi => "riscv64",
		}
	}
}
