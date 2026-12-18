//! Implements basic functions to realize a simple in-memory file system

use alloc::borrow::ToOwned;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::mem::MaybeUninit;

use async_lock::{Mutex, RwLock};

use crate::errno::Errno;
use crate::executor::block_on;
use crate::fd::{AccessPermission, Fd, ObjectInterface, OpenOption, PollEvent};
use crate::fs::{DirectoryEntry, FileAttr, FileType, NodeKind, SeekWhence, VfsNode};
use crate::syscalls::DirentFormat;
use crate::time::timespec;
use crate::{arch, io};

/// Sets the given times and updates the status change time.
fn set_times(attr: &mut FileAttr, atime: Option<timespec>, mtime: Option<timespec>) {
	if let Some(atime) = atime {
		attr.st_atim = atime;
	}
	if let Some(mtime) = mtime {
		attr.st_mtim = mtime;
	}
	let microseconds = arch::kernel::systemtime::now_micros();
	attr.st_ctim = timespec::from_usec(microseconds as i64);
}

#[derive(Debug)]
pub(crate) struct RomFileInner {
	pub data: &'static [u8],
	pub attr: RwLock<FileAttr>,
}

impl RomFileInner {
	pub fn new(data: &'static [u8], attr: FileAttr) -> Self {
		Self {
			data,
			attr: RwLock::new(attr),
		}
	}
}

pub struct RomFileInterface {
	/// Position within the file
	pos: Mutex<usize>,
	/// File content
	inner: Arc<RomFileInner>,
}

impl ObjectInterface for RomFileInterface {
	async fn poll(&self, event: PollEvent) -> io::Result<PollEvent> {
		let len = self.inner.data.len();
		let pos = *self.pos.lock().await;

		let ret = if pos < len {
			event.intersection(PollEvent::POLLIN | PollEvent::POLLRDNORM | PollEvent::POLLRDBAND)
		} else {
			PollEvent::empty()
		};

		Ok(ret)
	}

	async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
		{
			let microseconds = arch::kernel::systemtime::now_micros();
			let t = timespec::from_usec(microseconds as i64);
			self.inner.attr.write().await.st_atim = t;
		}

		let vec = self.inner.data;
		let mut pos_guard = self.pos.lock().await;
		let pos = *pos_guard;

		if pos >= vec.len() {
			return Ok(0);
		}

		let len = (vec.len() - pos).min(buf.len());
		buf[..len].copy_from_slice(&vec[pos..pos + len]);
		*pos_guard = pos + len;

		Ok(len)
	}

	async fn lseek(&self, offset: isize, whence: SeekWhence) -> io::Result<isize> {
		// NOTE: Allocations can never be larger than `isize::MAX` bytes.
		let data_len = self.inner.data.len() as isize;

		let mut pos_guard = self.pos.lock().await;

		let new_pos = match whence {
			SeekWhence::Set => offset,
			SeekWhence::Cur => (*pos_guard as isize)
				.checked_add(offset)
				.ok_or(Errno::Overflow)?,
			SeekWhence::End => data_len.checked_add(offset).ok_or(Errno::Overflow)?,
			_ => return Err(Errno::Inval),
		};

		// Seeking past the end is allowed and does not change the file.
		if new_pos < 0 {
			return Err(Errno::Inval);
		}

		*pos_guard = new_pos as usize;
		Ok(new_pos)
	}

	async fn fstat(&self) -> io::Result<FileAttr> {
		Ok(*self.inner.attr.read().await)
	}

	async fn set_times(&self, atime: Option<timespec>, mtime: Option<timespec>) -> io::Result<()> {
		let mut attr = self.inner.attr.write().await;
		set_times(&mut attr, atime, mtime);
		Ok(())
	}
}

impl RomFileInterface {
	pub fn new(inner: Arc<RomFileInner>) -> Self {
		Self {
			pos: Mutex::new(0),
			inner,
		}
	}
}

#[derive(Debug)]
pub(crate) struct RamFileInner {
	pub data: Vec<u8>,
	pub attr: FileAttr,
}

pub struct RamFileInterface {
	/// Position within the file
	pos: Mutex<usize>,
	/// File content
	inner: Arc<RwLock<RamFileInner>>,
	/// Flags the file was opened with
	opt: OpenOption,
}

impl ObjectInterface for RamFileInterface {
	async fn poll(&self, event: PollEvent) -> io::Result<PollEvent> {
		let len = self.inner.read().await.data.len();
		let pos = *self.pos.lock().await;

		let mut available = PollEvent::POLLOUT | PollEvent::POLLWRNORM | PollEvent::POLLWRBAND;

		if pos < len {
			available.insert(PollEvent::POLLIN | PollEvent::POLLRDNORM | PollEvent::POLLRDBAND);
		}

		Ok(event & available)
	}

	async fn read(&self, buf: &mut [u8]) -> io::Result<usize> {
		if !self.opt.is_readable() {
			return Err(Errno::Badf);
		}

		{
			let microseconds = arch::kernel::systemtime::now_micros();
			let t = timespec::from_usec(microseconds as i64);
			let mut guard = self.inner.write().await;
			guard.attr.st_atim = t;
		}

		let guard = self.inner.read().await;
		let mut pos_guard = self.pos.lock().await;
		let pos = *pos_guard;

		if pos >= guard.data.len() {
			return Ok(0);
		}

		let len = if guard.data.len() - pos < buf.len() {
			guard.data.len() - pos
		} else {
			buf.len()
		};

		buf[..len].copy_from_slice(&guard.data[pos..pos + len]);
		*pos_guard = pos + len;

		Ok(len)
	}

	async fn write(&self, buf: &[u8]) -> io::Result<usize> {
		if !self.opt.is_writable() {
			return Err(Errno::Badf);
		}

		let microseconds = arch::kernel::systemtime::now_micros();
		let t = timespec::from_usec(microseconds as i64);
		let mut guard = self.inner.write().await;
		let mut pos_guard = self.pos.lock().await;
		let pos = if self.opt.contains(OpenOption::O_APPEND) {
			guard.data.len()
		} else {
			*pos_guard
		};

		let end = pos.checked_add(buf.len()).ok_or(Errno::Fbig)?;
		if end > guard.data.len() {
			// The position may be far past the end after `lseek`. Fail instead of
			// aborting the kernel if the gap cannot be allocated.
			let additional = end - guard.data.len();
			guard
				.data
				.try_reserve_exact(additional)
				.map_err(|_| Errno::Nospc)?;
			guard.data.resize(end, 0);
			guard.attr.st_size = guard.data.len().try_into().unwrap();
		}

		guard.attr.st_atim = t;
		guard.attr.st_mtim = t;
		guard.attr.st_ctim = t;

		guard.data[pos..end].copy_from_slice(buf);
		*pos_guard = end;

		Ok(buf.len())
	}

	async fn lseek(&self, offset: isize, whence: SeekWhence) -> io::Result<isize> {
		let guard = self.inner.read().await;
		let mut pos_guard = self.pos.lock().await;

		// NOTE: Allocations can never be larger than `isize::MAX` bytes.
		let data_len = guard.data.len() as isize;

		let new_pos = match whence {
			SeekWhence::Set => offset,
			SeekWhence::Cur => (*pos_guard as isize)
				.checked_add(offset)
				.ok_or(Errno::Overflow)?,
			SeekWhence::End => data_len.checked_add(offset).ok_or(Errno::Overflow)?,
			_ => return Err(Errno::Inval),
		};

		if new_pos < 0 {
			return Err(Errno::Inval);
		}

		// Seeking past the end does not change the file size. A later `write`
		// fills the gap with zeros.
		*pos_guard = new_pos as usize;

		Ok(new_pos)
	}

	async fn fstat(&self) -> io::Result<FileAttr> {
		let guard = self.inner.read().await;
		Ok(guard.attr)
	}

	async fn set_times(&self, atime: Option<timespec>, mtime: Option<timespec>) -> io::Result<()> {
		set_times(&mut self.inner.write().await.attr, atime, mtime);
		Ok(())
	}

	async fn truncate(&self, size: usize) -> io::Result<()> {
		if !self.opt.is_writable() {
			return Err(Errno::Inval);
		}

		let mut guard = self.inner.write().await;
		guard.data.resize(size, 0);
		guard.attr.st_size = size as i64;
		Ok(())
	}

	async fn chmod(&self, access_permission: AccessPermission) -> io::Result<()> {
		let mut guard = self.inner.write().await;
		guard.attr.st_mode = access_permission;
		Ok(())
	}
}

impl RamFileInterface {
	pub fn new(inner: Arc<RwLock<RamFileInner>>, opt: OpenOption) -> Self {
		Self {
			pos: Mutex::new(0),
			inner,
			opt,
		}
	}
}

#[derive(Debug)]
pub(crate) struct RomFile {
	data: Arc<RomFileInner>,
}

impl VfsNode for RomFile {
	fn traverse_set_times(
		&self,
		path: &str,
		atime: Option<timespec>,
		mtime: Option<timespec>,
	) -> io::Result<()> {
		if !path.is_empty() {
			return Err(Errno::Notdir);
		}

		block_on(
			async {
				set_times(&mut *self.data.attr.write().await, atime, mtime);
				Ok(())
			},
			None,
		)
	}

	fn get_kind(&self) -> NodeKind {
		NodeKind::File
	}

	fn get_object(&self, _opt: OpenOption) -> io::Result<Arc<RwLock<Fd>>> {
		Ok(Arc::new(RwLock::new(
			RomFileInterface::new(self.data.clone()).into(),
		)))
	}

	fn get_file_attributes(&self) -> io::Result<FileAttr> {
		block_on(async { Ok(*self.data.attr.read().await) }, None)
	}

	fn traverse_lstat(&self, path: &str) -> io::Result<FileAttr> {
		if !path.is_empty() {
			return Err(Errno::Badf);
		}

		self.get_file_attributes()
	}

	fn traverse_stat(&self, path: &str) -> io::Result<FileAttr> {
		if !path.is_empty() {
			return Err(Errno::Badf);
		}

		self.get_file_attributes()
	}
}

impl RomFile {
	pub fn new(data: &'static [u8], mode: AccessPermission) -> Self {
		let microseconds = arch::kernel::systemtime::now_micros();
		let t = timespec::from_usec(microseconds as i64);
		let attr = FileAttr {
			st_size: data.len().try_into().unwrap(),
			st_mode: mode | AccessPermission::S_IFREG,
			st_atim: t,
			st_mtim: t,
			st_ctim: t,
			..Default::default()
		};

		Self {
			data: Arc::new(RomFileInner::new(data, attr)),
		}
	}
}

#[derive(Debug, Clone)]
pub(crate) struct RamFile {
	data: Arc<RwLock<RamFileInner>>,
}

impl VfsNode for RamFile {
	fn traverse_set_times(
		&self,
		path: &str,
		atime: Option<timespec>,
		mtime: Option<timespec>,
	) -> io::Result<()> {
		if !path.is_empty() {
			return Err(Errno::Notdir);
		}

		block_on(
			async {
				set_times(&mut self.data.write().await.attr, atime, mtime);
				Ok(())
			},
			None,
		)
	}

	fn get_kind(&self) -> NodeKind {
		NodeKind::File
	}

	fn get_object(&self, opt: OpenOption) -> io::Result<Arc<RwLock<Fd>>> {
		if opt.contains(OpenOption::O_TRUNC) && opt.is_writable() {
			block_on(
				async {
					let mut guard = self.data.write().await;
					guard.data.clear();
					guard.attr.st_size = 0;
					Ok(())
				},
				None,
			)?;
		}

		Ok(Arc::new(RwLock::new(
			RamFileInterface::new(self.data.clone(), opt).into(),
		)))
	}

	fn get_file_attributes(&self) -> io::Result<FileAttr> {
		block_on(async { Ok(self.data.read().await.attr) }, None)
	}

	fn traverse_lstat(&self, path: &str) -> io::Result<FileAttr> {
		if !path.is_empty() {
			return Err(Errno::Badf);
		}

		self.get_file_attributes()
	}

	fn traverse_stat(&self, path: &str) -> io::Result<FileAttr> {
		if !path.is_empty() {
			return Err(Errno::Badf);
		}

		self.get_file_attributes()
	}
}

impl RamFile {
	pub fn new(mode: AccessPermission) -> Self {
		Self::new_with_data(Vec::new(), mode)
	}

	fn new_with_data(data: Vec<u8>, mode: AccessPermission) -> Self {
		let microseconds = arch::kernel::systemtime::now_micros();
		let t = timespec::from_usec(microseconds as i64);
		let attr = FileAttr {
			st_mode: mode | AccessPermission::S_IFREG,
			st_atim: t,
			st_mtim: t,
			st_ctim: t,
			..Default::default()
		};

		Self {
			data: Arc::new(RwLock::new(RamFileInner { data, attr })),
		}
	}
}

pub struct MemDirectoryInterface {
	/// Directory entries
	inner: Arc<RwLock<BTreeMap<String, Box<dyn VfsNode>>>>,
	attr: Arc<RwLock<FileAttr>>,
	read_idx: Mutex<usize>,
}

impl MemDirectoryInterface {
	pub fn new(
		inner: Arc<RwLock<BTreeMap<String, Box<dyn VfsNode>>>>,
		attr: Arc<RwLock<FileAttr>>,
	) -> Self {
		Self {
			inner,
			attr,
			read_idx: Mutex::new(0),
		}
	}
}

impl ObjectInterface for MemDirectoryInterface {
	async fn getdents(
		&self,
		buf: &mut [MaybeUninit<u8>],
		format: DirentFormat,
	) -> io::Result<usize> {
		let mut buf_offset: usize = 0;
		let mut read_idx = self.read_idx.lock().await;
		for (name, node) in self.inner.read().await.iter().skip(*read_idx) {
			let d_type = match node.get_kind() {
				NodeKind::File => FileType::RegularFile,
				NodeKind::Directory => FileType::Directory,
			};
			let Some(next_dirent) = format.write_entry(
				buf,
				buf_offset,
				1, // TODO: we don't have inodes in the mem filesystem. Maybe this could lead to problems
				d_type,
				name.as_bytes(),
			) else {
				if buf_offset == 0 {
					// Buffer too small to hold even one entry
					return Err(Errno::Inval);
				}
				// Buffer full -> return bytes written so far; caller retries from rsp_offset
				break;
			};

			*read_idx += 1;
			buf_offset = next_dirent;
		}
		Ok(buf_offset)
	}

	/// lseek for a directory entry is the equivalent for seekdir on linux. But on Hermit this is
	/// logically the same operation, so we can just use the same fn in the backend.
	/// Any other offset than 0 is not supported. (Mostly because it doesn't make any sense, as
	/// userspace applications have no way of knowing valid offsets)
	async fn lseek(&self, offset: isize, whence: SeekWhence) -> io::Result<isize> {
		if whence != SeekWhence::Set && offset != 0 {
			error!("Invalid offset for directory lseek ({offset})");
			return Err(Errno::Inval);
		}
		*self.read_idx.lock().await = offset as usize;
		Ok(offset)
	}

	async fn fstat(&self) -> io::Result<FileAttr> {
		Ok(*self.attr.read().await)
	}

	async fn set_times(&self, atime: Option<timespec>, mtime: Option<timespec>) -> io::Result<()> {
		set_times(&mut *self.attr.write().await, atime, mtime);
		Ok(())
	}
}

#[derive(Debug)]
pub(crate) struct MemDirectory {
	inner: Arc<RwLock<BTreeMap<String, Box<dyn VfsNode>>>>,
	attr: Arc<RwLock<FileAttr>>,
}

impl MemDirectory {
	pub fn new(mode: AccessPermission) -> Self {
		let microseconds = arch::kernel::systemtime::now_micros();
		let t = timespec::from_usec(microseconds as i64);

		Self {
			inner: Arc::new(RwLock::new(BTreeMap::new())),
			attr: Arc::new(RwLock::new(FileAttr {
				st_mode: mode | AccessPermission::S_IFDIR,
				st_atim: t,
				st_mtim: t,
				st_ctim: t,
				..Default::default()
			})),
		}
	}

	#[cfg(feature = "initramfs")]
	pub fn try_extend_from_image(&self, image: &'static [u8]) -> io::Result<()> {
		let tar_archive_ref = tar_no_std::TarArchiveRef::new(image).map_err(|e| {
			error!("[Hermit image] Tar file has invalid format: {e:?}");
			Errno::Inval
		})?;

		for entry in tar_archive_ref.entries() {
			let filename = entry.filename();
			let filename = filename.as_str().map_err(|e| {
				error!(
					"[Hermit image] Tar entry has not supported filename (non UTF-8): {filename:?}; {e}",
				);
				Errno::Inval
			})?;
			if filename.is_empty() {
				continue;
			}
			debug!("[Hermit image] Processing tar entry: {filename}");

			let mode = match entry.posix_header().mode.to_flags() {
				Ok(mode) => mode,
				Err(e) => {
					error!(
						"[Hermit image] Tar entry {filename:?} has invalid mode: {:?}; {e}",
						entry.posix_header().mode,
					);
					continue;
				}
			};
			let mode = AccessPermission::from_bits(mode.bits() as u32).ok_or_else(|| {
				error!("[Hermit image] Tar entry {filename:?} has invalid mode: {mode:?}");
				Errno::Inval
			})?;

			for (i, _) in filename.match_indices("/") {
				let part = &filename[..i];
				if self.traverse_lstat(part).is_err() {
					self.traverse_mkdir(
						part,
						AccessPermission::S_IRUSR
							| AccessPermission::S_IWUSR
							| AccessPermission::S_IRGRP,
					)
					.inspect_err(|e| {
						error!("[Hermit image] Unable to mkdir {part:?}: {e}");
					})?;
				}
			}

			self.traverse_create_file(filename, entry.data(), mode)
				.inspect_err(|e| {
					error!("[Hermit image] Unable to write entry {filename:?}: {e}");
				})?;
		}

		Ok(())
	}

	async fn async_traverse_open(
		&self,
		path: &str,
		opt: OpenOption,
		mode: AccessPermission,
	) -> io::Result<Arc<RwLock<Fd>>> {
		let (component, rest) = path.split_once("/").unwrap_or((path, ""));

		if !rest.is_empty() {
			let inner = self.inner.read().await;
			let directory = inner.get(component).ok_or(Errno::Noent)?;
			return directory.traverse_open(rest, opt, mode);
		}

		let mut inner = self.inner.write().await;
		let Some(file) = inner.get(component) else {
			if opt.contains(OpenOption::O_CREAT) {
				let file = Box::new(RamFile::new(mode));
				inner.insert(component.to_owned(), file.clone());
				return file.get_object(opt);
			}

			return Err(Errno::Noent);
		};

		if opt.contains(OpenOption::O_CREAT | OpenOption::O_EXCL) {
			return Err(Errno::Exist);
		}

		if opt.contains(OpenOption::O_DIRECTORY) && file.get_kind() != NodeKind::Directory {
			return Err(Errno::Notdir);
		}

		if file.get_kind() != NodeKind::File && file.get_kind() != NodeKind::Directory {
			return Err(Errno::Noent);
		}

		file.get_object(opt)
	}
}

impl VfsNode for MemDirectory {
	fn get_kind(&self) -> NodeKind {
		NodeKind::Directory
	}

	fn get_object(&self, _opt: OpenOption) -> io::Result<Arc<RwLock<Fd>>> {
		Ok(Arc::new(RwLock::new(
			MemDirectoryInterface::new(self.inner.clone(), self.attr.clone()).into(),
		)))
	}

	fn get_file_attributes(&self) -> io::Result<FileAttr> {
		block_on(async { Ok(*self.attr.read().await) }, None)
	}

	fn traverse_set_times(
		&self,
		path: &str,
		atime: Option<timespec>,
		mtime: Option<timespec>,
	) -> io::Result<()> {
		let (component, rest) = path.split_once('/').unwrap_or((path, ""));

		block_on(
			async {
				if component.is_empty() {
					set_times(&mut *self.attr.write().await, atime, mtime);
					return Ok(());
				}

				let inner = self.inner.read().await;
				let node = inner.get(component).ok_or(Errno::Noent)?;
				if !rest.is_empty() && node.get_kind() != NodeKind::Directory {
					return Err(Errno::Notdir);
				}
				node.traverse_set_times(rest, atime, mtime)
			},
			None,
		)
	}

	fn traverse_mkdir(&self, path: &str, mode: AccessPermission) -> io::Result<()> {
		block_on(
			async {
				let (component, rest) = path.split_once("/").unwrap_or((path, ""));
				if component.is_empty() {
					return Err(Errno::Noent);
				}

				if let Some(directory) = self.inner.read().await.get(component) {
					if rest.is_empty() {
						return Err(Errno::Exist);
					}
					return directory.traverse_mkdir(rest, mode);
				}

				if !rest.is_empty() {
					return Err(Errno::Badf);
				}

				self.inner
					.write()
					.await
					.insert(component.to_owned(), Box::new(MemDirectory::new(mode)));
				Ok(())
			},
			None,
		)
	}

	fn traverse_rmdir(&self, path: &str) -> io::Result<()> {
		block_on(
			async {
				let (component, rest) = path.split_once("/").unwrap_or((path, ""));

				if !rest.is_empty() {
					let inner = &*self.inner.read().await;
					let directory = inner.get(component).ok_or(Errno::Badf)?;
					return directory.traverse_rmdir(rest);
				}

				let mut guard = self.inner.write().await;

				let obj = guard.remove(component).ok_or(Errno::Noent)?;
				if obj.get_kind() != NodeKind::Directory {
					guard.insert(component.to_owned(), obj);
					return Err(Errno::Notdir);
				}
				if !obj.traverse_readdir("")?.is_empty() {
					guard.insert(component.to_owned(), obj);
					return Err(Errno::Notempty);
				}

				Ok(())
			},
			None,
		)
	}

	fn traverse_unlink(&self, path: &str) -> io::Result<()> {
		block_on(
			async {
				let (component, rest) = path.split_once("/").unwrap_or((path, ""));

				if !rest.is_empty() {
					let inner = self.inner.read().await;
					let directory = inner.get(component).ok_or(Errno::Badf)?;
					return directory.traverse_unlink(rest);
				}

				let mut guard = self.inner.write().await;

				let obj = guard.remove(component).ok_or(Errno::Noent)?;
				if obj.get_kind() != NodeKind::File {
					guard.insert(component.to_owned(), obj);
					return Err(Errno::Isdir);
				}

				Ok(())
			},
			None,
		)
	}

	fn traverse_rename(&self, old: &str, new: &str) -> io::Result<()> {
		block_on(
			async {
				let (old_component, old_rest) = old.split_once('/').unwrap_or((old, ""));
				let (new_component, new_rest) = new.split_once('/').unwrap_or((new, ""));
				if old_component.is_empty() || new_component.is_empty() {
					return Err(Errno::Inval);
				}

				if !old_rest.is_empty() && !new_rest.is_empty() && old_component == new_component {
					let inner = self.inner.read().await;
					let directory = inner.get(old_component).ok_or(Errno::Noent)?;
					if directory.get_kind() != NodeKind::Directory {
						return Err(Errno::Notdir);
					}
					return directory.traverse_rename(old_rest, new_rest);
				}

				// Moving between directories is not supported yet.
				if !old_rest.is_empty() || !new_rest.is_empty() {
					return Err(Errno::Xdev);
				}

				let mut guard = self.inner.write().await;
				let kind = guard.get(old_component).ok_or(Errno::Noent)?.get_kind();
				if (old.ends_with('/') || new.ends_with('/')) && kind != NodeKind::Directory {
					return Err(Errno::Notdir);
				}
				if old_component == new_component {
					return Ok(());
				}

				if let Some(target) = guard.get(new_component) {
					match (kind, target.get_kind()) {
						(NodeKind::File, NodeKind::Directory) => return Err(Errno::Isdir),
						(NodeKind::Directory, NodeKind::File) => return Err(Errno::Notdir),
						(NodeKind::Directory, NodeKind::Directory)
							if !target.traverse_readdir("")?.is_empty() =>
						{
							return Err(Errno::Notempty);
						}
						_ => {}
					}
				}

				let node = guard.remove(old_component).unwrap();
				guard.insert(new_component.to_owned(), node);
				Ok(())
			},
			None,
		)
	}

	fn traverse_readdir(&self, path: &str) -> io::Result<Vec<DirectoryEntry>> {
		block_on(
			async {
				if let Some((component, rest)) = path.split_once("/") {
					let inner = self.inner.read().await;
					let directory = inner.get(component).ok_or(Errno::Badf)?;
					return directory.traverse_readdir(rest);
				};

				if !path.is_empty() {
					let inner = self.inner.read().await;
					let directory = inner.get(path).ok_or(Errno::Badf)?;
					return directory.traverse_readdir("");
				}

				let mut entries = Vec::new();
				for name in self.inner.read().await.keys() {
					entries.push(DirectoryEntry::new(name.clone()));
				}

				Ok(entries)
			},
			None,
		)
	}

	fn traverse_lstat(&self, path: &str) -> io::Result<FileAttr> {
		block_on(
			async {
				let (component, rest) = path.split_once("/").unwrap_or((path, ""));
				let inner = self.inner.read().await;
				let node = inner.get(component).ok_or(Errno::Badf)?;

				if !rest.is_empty() {
					if node.get_kind() == NodeKind::File {
						Err(Errno::Notdir)?;
					}

					return node.traverse_lstat(rest);
				}

				node.get_file_attributes()
			},
			None,
		)
	}

	fn traverse_stat(&self, path: &str) -> io::Result<FileAttr> {
		block_on(
			async {
				let (component, rest) = path.split_once("/").unwrap_or((path, ""));
				let inner = self.inner.read().await;
				let node = inner.get(component).ok_or(Errno::Badf)?;

				if !rest.is_empty() {
					if node.get_kind() == NodeKind::File {
						Err(Errno::Notdir)?;
					}

					return node.traverse_stat(rest);
				}

				node.get_file_attributes()
			},
			None,
		)
	}

	fn traverse_mount(&self, path: &str, obj: Box<dyn VfsNode>) -> io::Result<()> {
		block_on(
			async {
				let (component, rest) = path.split_once("/").unwrap_or((path, ""));

				if component.is_empty() {
					return Err(Errno::Exist);
				}

				if let Some(directory) = self.inner.read().await.get(component) {
					return directory.traverse_mount(rest, obj);
				}

				if !rest.is_empty() {
					return Err(Errno::Badf);
				}

				self.inner.write().await.insert(component.to_owned(), obj);
				Ok(())
			},
			None,
		)
	}

	fn traverse_open(
		&self,
		path: &str,
		opt: OpenOption,
		mode: AccessPermission,
	) -> io::Result<Arc<RwLock<Fd>>> {
		block_on(self.async_traverse_open(path, opt, mode), None)
	}

	fn traverse_create_file(
		&self,
		path: &str,
		data: &'static [u8],
		mode: AccessPermission,
	) -> io::Result<()> {
		block_on(
			async {
				let (component, rest) = path.split_once("/").unwrap_or((path, ""));

				if !rest.is_empty() {
					let inner = self.inner.read().await;
					let directory = inner.get(component).ok_or(Errno::Noent)?;
					return directory.traverse_create_file(rest, data, mode);
				}

				let file: Box<dyn VfsNode> = if mode.contains(AccessPermission::S_IWUSR)
					|| mode.contains(AccessPermission::S_IWGRP)
					|| mode.contains(AccessPermission::S_IWOTH)
				{
					Box::new(RamFile::new_with_data(data.to_vec(), mode))
				} else {
					Box::new(RomFile::new(data, mode))
				};

				self.inner.write().await.insert(component.to_owned(), file);
				Ok(())
			},
			None,
		)
	}
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
	use super::*;

	const MODE: AccessPermission = AccessPermission::from_bits_retain(0o777);

	fn root() -> MemDirectory {
		MemDirectory::new(MODE)
	}

	fn names(entries: &[DirectoryEntry]) -> Vec<&str> {
		entries.iter().map(|entry| entry.name.as_str()).collect()
	}

	#[test]
	fn mkdir_existing_fails() {
		let root = root();
		assert!(root.traverse_mkdir("a", MODE).is_ok());
		assert_eq!(root.traverse_mkdir("a", MODE), Err(Errno::Exist));
		assert_eq!(names(&root.traverse_readdir("").unwrap()), ["a"]);
		assert!(root.traverse_readdir("a").unwrap().is_empty());
	}

	#[test]
	fn mkdir_nested_existing_fails() {
		let root = root();
		assert!(root.traverse_mkdir("a", MODE).is_ok());
		assert!(root.traverse_mkdir("a/b", MODE).is_ok());
		assert_eq!(root.traverse_mkdir("a/b", MODE), Err(Errno::Exist));
		assert_eq!(names(&root.traverse_readdir("a").unwrap()), ["b"]);
	}

	#[test]
	fn mkdir_empty_path_fails() {
		let root = root();
		assert_eq!(root.traverse_mkdir("", MODE), Err(Errno::Noent));
	}

	#[test]
	fn rmdir_notempty_fails() {
		let root = root();
		assert!(root.traverse_mkdir("a", MODE).is_ok());
		assert!(root.traverse_mkdir("a/b", MODE).is_ok());

		assert_eq!(root.traverse_rmdir("a"), Err(Errno::Notempty));
		assert_eq!(names(&root.traverse_readdir("").unwrap()), ["a"]);
		assert_eq!(names(&root.traverse_readdir("a").unwrap()), ["b"]);

		assert!(root.traverse_rmdir("a/b").is_ok());
		assert!(root.traverse_rmdir("a").is_ok());
		assert!(root.traverse_readdir("").unwrap().is_empty());
	}

	#[test]
	fn rmdir_missing_fails() {
		let root = root();
		assert_eq!(root.traverse_rmdir("a"), Err(Errno::Noent));
	}

	#[test]
	fn rename_file() {
		let root = root();
		assert!(root.traverse_create_file("a", &[], MODE).is_ok());
		assert!(root.traverse_rename("a", "b").is_ok());
		assert_eq!(names(&root.traverse_readdir("").unwrap()), ["b"]);
	}

	#[test]
	fn rename_nested_dir() {
		let root = root();
		assert!(root.traverse_mkdir("p", MODE).is_ok());
		assert!(root.traverse_mkdir("p/d", MODE).is_ok());
		assert!(root.traverse_rename("p/d", "p/e").is_ok());
		assert_eq!(names(&root.traverse_readdir("p").unwrap()), ["e"]);
	}

	#[test]
	fn rename_missing_fails() {
		let root = root();
		assert_eq!(root.traverse_rename("a", "b"), Err(Errno::Noent));
	}

	#[test]
	fn rename_file_over_file() {
		let root = root();
		assert!(root.traverse_create_file("a", &[], MODE).is_ok());
		assert!(root.traverse_create_file("b", &[], MODE).is_ok());
		assert!(root.traverse_rename("a", "b").is_ok());
		assert_eq!(names(&root.traverse_readdir("").unwrap()), ["b"]);
	}

	#[test]
	fn rename_file_over_dir_fails() {
		let root = root();
		assert!(root.traverse_create_file("a", &[], MODE).is_ok());
		assert!(root.traverse_mkdir("b", MODE).is_ok());
		assert_eq!(root.traverse_rename("a", "b"), Err(Errno::Isdir));
	}

	#[test]
	fn rename_dir_over_file_fails() {
		let root = root();
		assert!(root.traverse_mkdir("a", MODE).is_ok());
		assert!(root.traverse_create_file("b", &[], MODE).is_ok());
		assert_eq!(root.traverse_rename("a", "b"), Err(Errno::Notdir));
	}

	#[test]
	fn rename_dir_over_dir() {
		let root = root();
		assert!(root.traverse_mkdir("a", MODE).is_ok());
		assert!(root.traverse_mkdir("b", MODE).is_ok());
		assert!(root.traverse_create_file("b/c", &[], MODE).is_ok());
		assert!(root.traverse_mkdir("e", MODE).is_ok());
		assert_eq!(root.traverse_rename("a", "b"), Err(Errno::Notempty));
		assert!(root.traverse_rename("a", "e").is_ok());
		assert_eq!(names(&root.traverse_readdir("").unwrap()), ["b", "e"]);
	}

	#[test]
	fn rename_trailing_slash() {
		let root = root();
		assert!(root.traverse_create_file("a", &[], MODE).is_ok());
		assert_eq!(root.traverse_rename("a/", "b"), Err(Errno::Notdir));
		assert!(root.traverse_mkdir("d", MODE).is_ok());
		assert!(root.traverse_rename("d/", "e").is_ok());
		assert_eq!(names(&root.traverse_readdir("").unwrap()), ["a", "e"]);
	}

	#[test]
	fn rename_cross_dir_fails() {
		let root = root();
		assert!(root.traverse_mkdir("x", MODE).is_ok());
		assert!(root.traverse_mkdir("y", MODE).is_ok());
		assert!(root.traverse_create_file("x/a", &[], MODE).is_ok());
		assert_eq!(root.traverse_rename("x/a", "y/a"), Err(Errno::Xdev));
	}

	#[test]
	fn rename_to_self() {
		let root = root();
		assert!(root.traverse_create_file("a", &[], MODE).is_ok());
		assert!(root.traverse_rename("a", "a").is_ok());
		assert_eq!(names(&root.traverse_readdir("").unwrap()), ["a"]);
	}

	fn ts(tv_sec: i64, tv_nsec: i32) -> timespec {
		timespec { tv_sec, tv_nsec }
	}

	fn pair(t: timespec) -> (i64, i32) {
		(t.tv_sec, t.tv_nsec)
	}

	#[test]
	fn set_times_file() {
		let root = root();
		root.traverse_create_file("f", &[], MODE).unwrap();
		let obj = root.traverse_open("f", OpenOption::O_RDWR, MODE).unwrap();
		let fstat = || block_on(async { obj.read().await.fstat().await }, None).unwrap();
		let mtime = pair(fstat().st_mtim);

		block_on(
			async { obj.read().await.set_times(Some(ts(10, 5)), None).await },
			None,
		)
		.unwrap();
		let attr = fstat();
		assert_eq!(pair(attr.st_atim), (10, 5));
		assert_eq!(pair(attr.st_mtim), mtime);

		block_on(
			async { obj.read().await.set_times(None, Some(ts(20, 7))).await },
			None,
		)
		.unwrap();
		let attr = fstat();
		assert_eq!(pair(attr.st_mtim), (20, 7));
		assert_eq!(pair(attr.st_atim), (10, 5));
	}

	#[test]
	fn set_times_dir() {
		let root = root();
		root.traverse_mkdir("d", MODE).unwrap();
		let obj = root
			.traverse_open("d", OpenOption::O_DIRECTORY, MODE)
			.unwrap();

		block_on(
			async { obj.read().await.set_times(None, Some(ts(30, 1))).await },
			None,
		)
		.unwrap();
		let attr = block_on(async { obj.read().await.fstat().await }, None).unwrap();
		assert_eq!(pair(attr.st_mtim), (30, 1));
		assert_eq!(pair(root.traverse_stat("d").unwrap().st_mtim), (30, 1));
	}

	#[test]
	fn set_times_path() {
		let root = root();
		assert!(root.traverse_create_file("f", &[], MODE).is_ok());
		assert!(root.traverse_set_times("f", Some(ts(50, 3)), None).is_ok());
		assert_eq!(pair(root.traverse_stat("f").unwrap().st_atim), (50, 3));
		assert!(root.traverse_mkdir("d", MODE).is_ok());
		assert!(root.traverse_set_times("d", None, Some(ts(60, 4))).is_ok());
		assert_eq!(pair(root.traverse_stat("d").unwrap().st_mtim), (60, 4));
		assert!(root.traverse_set_times("d/f", None, None).is_err());
	}
}
