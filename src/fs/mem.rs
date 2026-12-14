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
	read_idx: Mutex<usize>,
}

impl MemDirectoryInterface {
	pub fn new(inner: Arc<RwLock<BTreeMap<String, Box<dyn VfsNode>>>>) -> Self {
		Self {
			inner,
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
}

#[derive(Debug)]
pub(crate) struct MemDirectory {
	inner: Arc<RwLock<BTreeMap<String, Box<dyn VfsNode>>>>,
	attr: FileAttr,
}

impl MemDirectory {
	pub fn new(mode: AccessPermission) -> Self {
		let microseconds = arch::kernel::systemtime::now_micros();
		let t = timespec::from_usec(microseconds as i64);

		Self {
			inner: Arc::new(RwLock::new(BTreeMap::new())),
			attr: FileAttr {
				st_mode: mode | AccessPermission::S_IFDIR,
				st_atim: t,
				st_mtim: t,
				st_ctim: t,
				..Default::default()
			},
		}
	}

	/// Moves `old` to `new` with the semantics of rename(2). `new` may be in
	/// another directory, but on another file system, `EXDEV` is returned.
	fn move_entry(&self, old: &str, new: &str) -> io::Result<()> {
		let is_dir = |attr: &FileAttr| attr.st_mode.contains(AccessPermission::S_IFDIR);
		let components = |path: &str| -> Vec<String> {
			path.split('/')
				.filter(|component| !component.is_empty())
				.map(str::to_owned)
				.collect()
		};

		let source_is_dir = is_dir(&self.traverse_lstat(old)?);
		if (old.ends_with('/') || new.ends_with('/')) && !source_is_dir {
			return Err(Errno::Notdir);
		}
		if components(old) == components(new) {
			return Ok(());
		}
		// A directory cannot be moved into itself.
		if source_is_dir && components(new).starts_with(&components(old)) {
			return Err(Errno::Inval);
		}

		match self.traverse_lstat(new) {
			Ok(target) => match (source_is_dir, is_dir(&target)) {
				(false, true) => return Err(Errno::Isdir),
				(true, false) => return Err(Errno::Notdir),
				(true, true) if !self.traverse_readdir(new)?.is_empty() => {
					return Err(Errno::Notempty);
				}
				_ => {}
			},
			Err(Errno::Noent) => {}
			Err(err) => return Err(err),
		}

		let mut node = Some(self.traverse_detach(old)?);
		match self.traverse_attach(new, &mut node) {
			Ok(_) => Ok(()),
			Err(err) => {
				self.traverse_attach(old, &mut node)?;
				Err(err)
			}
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
			MemDirectoryInterface::new(self.inner.clone()).into(),
		)))
	}

	fn get_file_attributes(&self) -> io::Result<FileAttr> {
		Ok(self.attr)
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
		let (old_component, old_rest) = old.split_once('/').unwrap_or((old, ""));
		let (new_component, new_rest) = new.split_once('/').unwrap_or((new, ""));
		if old_component.is_empty() || new_component.is_empty() {
			return Err(Errno::Inval);
		}

		// Both paths are below the same entry, which may be another file system.
		if !old_rest.is_empty() && !new_rest.is_empty() && old_component == new_component {
			return block_on(
				async {
					let inner = self.inner.read().await;
					let directory = inner.get(old_component).ok_or(Errno::Noent)?;
					if directory.get_kind() != NodeKind::Directory {
						return Err(Errno::Notdir);
					}
					directory.traverse_rename(old_rest, new_rest)
				},
				None,
			);
		}

		self.move_entry(old, new)
	}

	fn traverse_detach(&self, path: &str) -> io::Result<Box<dyn VfsNode>> {
		let (component, rest) = path.split_once('/').unwrap_or((path, ""));

		block_on(
			async {
				if !rest.is_empty() {
					let inner = self.inner.read().await;
					let directory = inner.get(component).ok_or(Errno::Noent)?;
					if directory.get_kind() != NodeKind::Directory {
						return Err(Errno::Notdir);
					}
					return directory.traverse_detach(rest);
				}

				self.inner
					.write()
					.await
					.remove(component)
					.ok_or(Errno::Noent)
			},
			None,
		)
	}

	fn traverse_attach(
		&self,
		path: &str,
		node: &mut Option<Box<dyn VfsNode>>,
	) -> io::Result<Option<Box<dyn VfsNode>>> {
		let (component, rest) = path.split_once('/').unwrap_or((path, ""));
		if component.is_empty() {
			return Err(Errno::Inval);
		}

		block_on(
			async {
				if !rest.is_empty() {
					let inner = self.inner.read().await;
					let directory = inner.get(component).ok_or(Errno::Noent)?;
					if directory.get_kind() != NodeKind::Directory {
						return Err(Errno::Notdir);
					}
					return directory.traverse_attach(rest, node);
				}

				let node = node.take().ok_or(Errno::Inval)?;
				Ok(self.inner.write().await.insert(component.to_owned(), node))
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
				let node = inner.get(component).ok_or(Errno::Noent)?;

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
				let node = inner.get(component).ok_or(Errno::Noent)?;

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
	fn rename_cross_dir() {
		let root = root();
		assert!(root.traverse_mkdir("x", MODE).is_ok());
		assert!(root.traverse_mkdir("y", MODE).is_ok());
		assert!(root.traverse_create_file("x/a", &[], MODE).is_ok());
		assert!(root.traverse_rename("x/a", "y/b").is_ok());
		assert!(root.traverse_readdir("x").unwrap().is_empty());
		assert_eq!(names(&root.traverse_readdir("y").unwrap()), ["b"]);

		assert!(root.traverse_rename("x", "y/x").is_ok());
		assert_eq!(names(&root.traverse_readdir("").unwrap()), ["y"]);
		assert_eq!(names(&root.traverse_readdir("y").unwrap()), ["b", "x"]);
	}

	#[test]
	fn rename_cross_dir_errors() {
		let root = root();
		assert!(root.traverse_mkdir("x", MODE).is_ok());
		assert!(root.traverse_mkdir("x/d", MODE).is_ok());
		assert!(root.traverse_mkdir("y", MODE).is_ok());
		assert!(root.traverse_create_file("y/f", &[], MODE).is_ok());
		assert!(root.traverse_mkdir("y/e", MODE).is_ok());
		assert!(root.traverse_create_file("y/e/g", &[], MODE).is_ok());

		assert_eq!(root.traverse_rename("x", "x/d/x"), Err(Errno::Inval));
		assert_eq!(root.traverse_rename("x/d", "y/f"), Err(Errno::Notdir));
		assert_eq!(root.traverse_rename("y/f", "x/d"), Err(Errno::Isdir));
		assert_eq!(root.traverse_rename("x/d", "y/e"), Err(Errno::Notempty));
		assert_eq!(root.traverse_rename("x/missing", "y/z"), Err(Errno::Noent));
		assert_eq!(root.traverse_rename("y/f/", "x/f"), Err(Errno::Notdir));
		assert_eq!(names(&root.traverse_readdir("x").unwrap()), ["d"]);
		assert_eq!(names(&root.traverse_readdir("y").unwrap()), ["e", "f"]);
	}

	#[test]
	fn rename_cross_dir_replaces_file() {
		let root = root();
		assert!(root.traverse_mkdir("x", MODE).is_ok());
		assert!(root.traverse_create_file("x/a", &[], MODE).is_ok());
		assert!(root.traverse_create_file("b", &[], MODE).is_ok());
		assert!(root.traverse_rename("x/a", "b").is_ok());
		assert!(root.traverse_readdir("x").unwrap().is_empty());
		assert_eq!(names(&root.traverse_readdir("").unwrap()), ["b", "x"]);
	}

	#[test]
	fn rename_to_itself_nonempty_dir() {
		let root = root();
		assert!(root.traverse_mkdir("d", MODE).is_ok());
		assert!(root.traverse_create_file("d/f", &[], MODE).is_ok());
		assert!(root.traverse_rename("d", "d").is_ok());
		assert!(root.traverse_rename("d/", "d").is_ok());
		assert_eq!(names(&root.traverse_readdir("d").unwrap()), ["f"]);
	}

	#[test]
	fn rename_to_self() {
		let root = root();
		assert!(root.traverse_create_file("a", &[], MODE).is_ok());
		assert!(root.traverse_rename("a", "a").is_ok());
		assert_eq!(names(&root.traverse_readdir("").unwrap()), ["a"]);
	}
}
