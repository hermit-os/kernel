mod artifact;
mod build;
#[cfg(feature = "ci")]
mod ci;
mod clippy;
mod object;
mod pe;
mod target;

use std::path::PathBuf;

use anyhow::Result;
use clap::Subcommand;
use xshell::Shell;

#[cfg(feature = "ci")]
pub use self::target::Target;

/// Build and test the loader.
#[derive(Subcommand)]
pub enum Loader {
	Build(build::Build),
	#[cfg(feature = "ci")]
	#[command(subcommand)]
	Ci(ci::Ci),
	Clippy(clippy::Clippy),
}

impl Loader {
	pub fn run(self) -> Result<()> {
		match self {
			Self::Build(build) => build.run(),
			#[cfg(feature = "ci")]
			Self::Ci(ci) => ci.run(),
			Self::Clippy(clippy) => clippy.run(),
		}
	}
}

pub fn root() -> PathBuf {
	crate::project_root().join("loader")
}

/// Returns a shell in the loader's root directory.
pub fn sh() -> Result<Shell> {
	let sh = Shell::new()?;
	sh.change_dir(root());
	Ok(sh)
}

/// Builds the loader for `target` in release mode and returns the path to the resulting image.
#[cfg(feature = "ci")]
pub fn build_for_ci(target: Target) -> Result<PathBuf> {
	let build = build::Build {
		artifact: artifact::Artifact {
			target,
			target_dir: None,
			release: true,
			profile: None,
		},
	};
	build.run()?;
	Ok(build.dist_object())
}
