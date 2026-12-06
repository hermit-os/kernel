use std::fs;
use std::io::{self, ErrorKind, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[cfg(target_os = "hermit")]
use hermit as _;

#[cfg(target_os = "hermit")]
const TEST_DIR: &str = "/root";
#[cfg(not(target_os = "hermit"))]
const TEST_DIR: &str = "/tmp/data";

fn main() {
	let test_path = Path::new(TEST_DIR);
	assert!(test_path.is_dir());
	let paths = fs::read_dir(test_path).unwrap();

	let path_to_new_dir = test_path.join("new_dir");

	assert!(!path_to_new_dir.exists());
	fs::create_dir(&path_to_new_dir).unwrap();
	assert!(path_to_new_dir.exists());

	for direntry in paths {
		let direntry = direntry.unwrap();
		println!("\nPath: {}", direntry.path().display());
		println!("Name: {}", direntry.file_name().into_string().unwrap());
		let file_type = direntry.file_type().unwrap();
		if file_type.is_dir() {
			println!("Is dir!");
		} else if file_type.is_file() {
			println!("Is file!");
			println!("Content: {}", fs::read_to_string(direntry.path()).unwrap());
			let file = fs::File::open(direntry.path()).unwrap();
			assert!(file.metadata().unwrap().is_file());
		} else if file_type.is_symlink() {
			println!("Is symlink!");
			println!(
				"Points to file: {:?}",
				fs::metadata(direntry.path()).unwrap().file_type().is_file()
			);
		} else {
			println!("Unknown type!");
		}

		let meta_data = direntry.metadata().unwrap();
		assert!(meta_data.file_type() == file_type);

		println!("Size: {} bytes", meta_data.len());
		println!("Accessed: {:?}", meta_data.accessed().unwrap());
		println!("Created: {:?}", meta_data.created().unwrap());
		println!("Modified: {:?}", meta_data.modified().unwrap());
		println!("Read only: {:?}", meta_data.permissions().readonly());
	}

	assert!(path_to_new_dir.exists());
	test_subdir(&path_to_new_dir);
	test_rename(&path_to_new_dir);
	test_set_times(&path_to_new_dir);
	fs::remove_dir(&path_to_new_dir).unwrap();
	assert!(!path_to_new_dir.exists());

	println!("Done.");
}

/// Creates and removes entries below a subdirectory, because the names
/// are resolved relative to the parent directory.
fn test_subdir(dir: &Path) {
	let sub_dir = dir.join("sub_dir");
	let file = sub_dir.join("file.txt");

	fs::create_dir(&sub_dir).unwrap();
	assert!(sub_dir.is_dir());

	let mut f = fs::File::create(&file).unwrap();
	f.write_all(b"Hello from a nested file").unwrap();
	drop(f);
	assert_eq!(
		fs::read_to_string(&file).unwrap(),
		"Hello from a nested file"
	);

	let names: Vec<_> = fs::read_dir(&sub_dir)
		.unwrap()
		.map(|entry| entry.unwrap().file_name())
		.collect();
	assert_eq!(names, ["file.txt"]);

	assert_eq!(
		fs::remove_dir(&sub_dir).unwrap_err().kind(),
		ErrorKind::DirectoryNotEmpty
	);
	assert!(file.is_file());

	fs::remove_file(&file).unwrap();
	assert_eq!(fs::metadata(&file).unwrap_err().kind(), ErrorKind::NotFound);
	assert_eq!(
		fs::remove_file(&file).unwrap_err().kind(),
		ErrorKind::NotFound
	);

	fs::remove_dir(&sub_dir).unwrap();
	assert!(!sub_dir.exists());
	assert_eq!(
		fs::remove_dir(&sub_dir).unwrap_err().kind(),
		ErrorKind::NotFound
	);
}

/// `std::fs::rename` is not supported on Hermit yet.
#[cfg(target_os = "hermit")]
fn rename(from: &str, to: &str) -> io::Result<()> {
	use std::ffi::CString;

	let from = CString::new(from).unwrap();
	let to = CString::new(to).unwrap();
	if unsafe { hermit_abi::rename(from.as_ptr(), to.as_ptr()) } < 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

#[cfg(not(target_os = "hermit"))]
fn rename(from: &str, to: &str) -> io::Result<()> {
	fs::rename(from, to)
}

fn test_rename(dir: &Path) {
	let dir = dir.to_str().unwrap();
	let path = |name: &str| format!("{dir}/{name}");

	fs::write(path("a"), "a").unwrap();
	rename(&path("a"), &path("b")).unwrap();
	assert!(!Path::new(&path("a")).exists());
	assert_eq!(fs::read_to_string(path("b")).unwrap(), "a");

	fs::write(path("c"), "c").unwrap();
	rename(&path("c"), &path("b")).unwrap();
	assert_eq!(fs::read_to_string(path("b")).unwrap(), "c");

	fs::create_dir(path("d")).unwrap();
	rename(&path("b"), &path("d/b")).unwrap();
	assert_eq!(fs::read_to_string(path("d/b")).unwrap(), "c");

	rename(&path("d/"), &path("e")).unwrap();
	assert!(Path::new(&path("e/b")).is_file());

	assert_eq!(
		rename(&path("e/b/"), &path("f")).unwrap_err().kind(),
		ErrorKind::NotADirectory
	);
	assert_eq!(
		rename(&path("missing"), &path("f")).unwrap_err().kind(),
		ErrorKind::NotFound
	);

	fs::create_dir(path("g")).unwrap();
	assert_eq!(
		rename(&path("g"), &path("e")).unwrap_err().kind(),
		ErrorKind::DirectoryNotEmpty
	);
	assert_eq!(
		rename(&path("e/b"), &path("g")).unwrap_err().kind(),
		ErrorKind::IsADirectory
	);

	fs::remove_file(path("e/b")).unwrap();
	fs::remove_dir(path("e")).unwrap();
	fs::remove_dir(path("g")).unwrap();
}

/// `File::set_times` is not supported on Hermit yet.
#[cfg(target_os = "hermit")]
fn set_times(file: &fs::File, atime: SystemTime, mtime: SystemTime) -> io::Result<()> {
	use std::os::fd::AsRawFd;

	let timespec = |time: SystemTime| {
		let time = time.duration_since(UNIX_EPOCH).unwrap();
		hermit_abi::timespec {
			tv_sec: time.as_secs().try_into().unwrap(),
			tv_nsec: time.subsec_nanos().try_into().unwrap(),
		}
	};
	let times = [timespec(atime), timespec(mtime)];
	if unsafe { hermit_abi::futimens(file.as_raw_fd(), times.as_ptr()) } < 0 {
		return Err(io::Error::last_os_error());
	}
	Ok(())
}

#[cfg(not(target_os = "hermit"))]
fn set_times(file: &fs::File, atime: SystemTime, mtime: SystemTime) -> io::Result<()> {
	file.set_times(fs::FileTimes::new().set_accessed(atime).set_modified(mtime))
}

fn test_set_times(dir: &Path) {
	let atime = UNIX_EPOCH + Duration::new(1_600_000_000, 123_456_789);
	let mtime = UNIX_EPOCH + Duration::new(1_700_000_000, 987_654_321);

	let file = dir.join("times");
	fs::write(&file, "times").unwrap();
	set_times(&fs::File::open(&file).unwrap(), atime, mtime).unwrap();
	let metadata = fs::metadata(&file).unwrap();
	assert_eq!(metadata.accessed().unwrap(), atime);
	assert_eq!(metadata.modified().unwrap(), mtime);
	fs::remove_file(&file).unwrap();

	let sub_dir = dir.join("times_dir");
	fs::create_dir(&sub_dir).unwrap();
	set_times(&fs::File::open(&sub_dir).unwrap(), atime, mtime).unwrap();
	assert_eq!(fs::metadata(&sub_dir).unwrap().modified().unwrap(), mtime);
	fs::remove_dir(&sub_dir).unwrap();
}
