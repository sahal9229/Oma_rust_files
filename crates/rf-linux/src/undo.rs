//! Thread-safe bounded Undo / Redo transaction log for Linux file operations.
//!
//! Records reversible operations for Trash (restores by exact FreeDesktop `backend_id`),
//! Move/Rename (reverse rename/transfer), and Copy (removes copied destination targets).

use std::fs;
use std::path::PathBuf;

use parking_lot::Mutex;
use rf_platform::{
    ConflictPolicy, PlatformFs, PlatformTrash, TransferKind, TransferRequest, TrashedRecord,
};

/// Default history capacity matching `rf-app`'s `MAX = 50`.
pub const DEFAULT_MAX_HISTORY: usize = 50;

/// Reversible filesystem transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Transaction {
    /// Items moved to Trash (`TrashedRecord` carries exact `original_path` and `.trashinfo` `backend_id`).
    Trash { records: Vec<TrashedRecord> },
    /// Moves or renames as `(from, to)` pairs.
    Move { pairs: Vec<(PathBuf, PathBuf)> },
    /// Copies as `(src, dst)` pairs.
    Copy { pairs: Vec<(PathBuf, PathBuf)> },
}

/// Thread-safe bounded Undo / Redo log.
#[derive(Debug)]
pub struct UndoLog {
    max_len: usize,
    state: Mutex<UndoState>,
}

#[derive(Debug, Default)]
struct UndoState {
    undo: Vec<Transaction>,
    redo: Vec<Transaction>,
}

impl Default for UndoLog {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_HISTORY)
    }
}

impl UndoLog {
    /// Creates an empty transaction log retaining at most `max_len` undo entries.
    pub fn new(max_len: usize) -> Self {
        Self {
            max_len: max_len.max(1),
            state: Mutex::new(UndoState::default()),
        }
    }

    /// Records a newly completed transaction and clears the redo stack.
    pub fn record(&self, tx: Transaction) {
        let mut st = self.state.lock();
        st.redo.clear();
        st.undo.push(tx);
        while st.undo.len() > self.max_len {
            st.undo.remove(0);
        }
    }

    pub fn undo_len(&self) -> usize {
        self.state.lock().undo.len()
    }

    pub fn redo_len(&self) -> usize {
        self.state.lock().redo.len()
    }

    pub fn can_undo(&self) -> bool {
        !self.state.lock().undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.state.lock().redo.is_empty()
    }

    pub fn clear(&self) {
        let mut st = self.state.lock();
        st.undo.clear();
        st.redo.clear();
    }

    /// Undoes the latest transaction and moves it to the redo stack.
    pub fn undo(&self, fs: &dyn PlatformFs, trash: &dyn PlatformTrash) -> anyhow::Result<Option<Transaction>> {
        let tx = {
            let mut st = self.state.lock();
            let Some(tx) = st.undo.pop() else { return Ok(None) };
            tx
        };

        let inverse_result = match &tx {
            Transaction::Trash { records } => {
                let items: Vec<rf_platform::TrashItem> = records
                    .iter()
                    .map(|r| rf_platform::TrashItem {
                        name: r
                            .original_path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_default(),
                        original_location: r.original_path.clone(),
                        deleted_ms: 0,
                        size: 0,
                        backend_id: r.backend_id.clone(),
                        is_dir: false,
                    })
                    .collect();
                trash.restore_items(&items).map(|()| tx.clone())
            }
            Transaction::Move { pairs } => {
                for (from, to) in pairs.iter().rev() {
                    move_exact(fs, to, from)?;
                }
                Ok(tx.clone())
            }
            Transaction::Copy { pairs } => {
                let targets: Vec<PathBuf> = pairs.iter().map(|(_, dst)| dst.clone()).collect();
                fs.delete_permanent(&targets, None)?;
                Ok(tx.clone())
            }
        };

        match inverse_result {
            Ok(redo_tx) => {
                self.state.lock().redo.push(redo_tx.clone());
                Ok(Some(redo_tx))
            }
            Err(e) => {
                // Keep transaction on undo stack if inverse failed so state isn't silently lost.
                self.state.lock().undo.push(tx);
                Err(e)
            }
        }
    }

    /// Redoes the latest undone transaction and pushes it back onto the undo stack.
    pub fn redo(&self, fs: &dyn PlatformFs, trash: &dyn PlatformTrash) -> anyhow::Result<Option<Transaction>> {
        let tx = {
            let mut st = self.state.lock();
            let Some(tx) = st.redo.pop() else { return Ok(None) };
            tx
        };

        let forward_result = match &tx {
            Transaction::Trash { records } => {
                let paths: Vec<PathBuf> = records.iter().map(|r| r.original_path.clone()).collect();
                trash
                    .trash_items(&paths, None)
                    .map(|new_records| Transaction::Trash { records: new_records })
            }
            Transaction::Move { pairs } => {
                for (from, to) in pairs {
                    move_exact(fs, from, to)?;
                }
                Ok(tx.clone())
            }
            Transaction::Copy { pairs } => {
                for (src, dst) in pairs {
                    copy_exact(fs, src, dst)?;
                }
                Ok(tx.clone())
            }
        };

        match forward_result {
            Ok(undo_tx) => {
                self.state.lock().undo.push(undo_tx.clone());
                Ok(Some(undo_tx))
            }
            Err(e) => {
                self.state.lock().redo.push(tx);
                Err(e)
            }
        }
    }
}

fn move_exact(fs: &dyn PlatformFs, src: &PathBuf, dst: &PathBuf) -> anyhow::Result<()> {
    let parent = dst
        .parent()
        .ok_or_else(|| anyhow::anyhow!("destination has no parent: {}", dst.display()))?;
    fs::create_dir_all(parent)?;
    if src.file_name() == dst.file_name() {
        fs.transfer_items(
            &TransferRequest {
                sources: vec![src.clone()],
                dest_dir: parent.to_path_buf(),
                kind: TransferKind::Move,
                conflict: ConflictPolicy::Ask,
            },
            None,
        )?;
        return Ok(());
    }
    if fs::symlink_metadata(dst).is_ok() {
        anyhow::bail!("destination already exists: {}", dst.display());
    }
    match fs::rename(src, dst) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            // Cross-device rename with differing filename: stage in parent then rename.
            let staged = parent.join(
                src.file_name()
                    .ok_or_else(|| anyhow::anyhow!("source has no file name"))?,
            );
            fs.transfer_items(
                &TransferRequest {
                    sources: vec![src.clone()],
                    dest_dir: parent.to_path_buf(),
                    kind: TransferKind::Move,
                    conflict: ConflictPolicy::Ask,
                },
                None,
            )?;
            if staged != *dst {
                fs::rename(staged, dst)?;
            }
            Ok(())
        }
        Err(e) => Err(e.into()),
    }
}

fn copy_exact(fs: &dyn PlatformFs, src: &PathBuf, dst: &PathBuf) -> anyhow::Result<()> {
    let parent = dst
        .parent()
        .ok_or_else(|| anyhow::anyhow!("destination has no parent: {}", dst.display()))?;
    fs::create_dir_all(parent)?;
    let src_name = src.file_name().ok_or_else(|| anyhow::anyhow!("source has no file name"))?;
    let dst_name = dst.file_name().ok_or_else(|| anyhow::anyhow!("destination has no file name"))?;
    if src_name == dst_name {
        fs.transfer_items(
            &TransferRequest {
                sources: vec![src.clone()],
                dest_dir: parent.to_path_buf(),
                kind: TransferKind::Copy,
                conflict: ConflictPolicy::Replace,
            },
            None,
        )?;
        return Ok(());
    }
    let stage = parent.join(format!(".rf-undo-stage-{}", std::process::id()));
    let _ = fs::remove_dir_all(&stage);
    fs::create_dir_all(&stage)?;
    let res = (|| -> anyhow::Result<()> {
        fs.transfer_items(
            &TransferRequest {
                sources: vec![src.clone()],
                dest_dir: stage.clone(),
                kind: TransferKind::Copy,
                conflict: ConflictPolicy::Replace,
            },
            None,
        )?;
        fs::rename(stage.join(src_name), dst)?;
        Ok(())
    })();
    let _ = fs::remove_dir_all(&stage);
    res
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::LinuxPlatform;
    use crate::trash::LinuxTrash;

    struct Guard(PathBuf);
    impl Drop for Guard {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn undo_redo_roundtrips_for_trash_move_rename_and_copy() {
        let base = std::env::temp_dir().join(format!("rf-linux-undo-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(base.join("work")).unwrap();
        let _guard = Guard(base.clone());

        let trash = LinuxTrash::with_home_trash(base.join("Trash"));
        let log = UndoLog::new(2);

        // 1. Copy + Undo + Redo
        let src = base.join("work/source.txt");
        let dst = base.join("work/copy.txt");
        fs::write(&src, b"undo-copy-data").unwrap();
        copy_exact(&LinuxPlatform, &src, &dst).unwrap();
        log.record(Transaction::Copy {
            pairs: vec![(src.clone(), dst.clone())],
        });
        assert!(dst.exists());
        log.undo(&LinuxPlatform, &trash).unwrap();
        assert!(!dst.exists());
        log.redo(&LinuxPlatform, &trash).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), b"undo-copy-data");

        // 2. Rename/Move + Undo + Redo
        let renamed = base.join("work/renamed.txt");
        fs::rename(&dst, &renamed).unwrap();
        log.record(Transaction::Move {
            pairs: vec![(dst.clone(), renamed.clone())],
        });
        log.undo(&LinuxPlatform, &trash).unwrap();
        assert!(dst.exists() && !renamed.exists());
        log.redo(&LinuxPlatform, &trash).unwrap();
        assert!(renamed.exists() && !dst.exists());

        // 3. Trash + Undo + Redo (capacity = 2 evicts oldest Copy record)
        let recs = trash.trash_items(&[renamed.clone()], None).unwrap();
        log.record(Transaction::Trash { records: recs });
        assert_eq!(log.undo_len(), 2, "bounded capacity enforced");
        assert!(!renamed.exists());

        log.undo(&LinuxPlatform, &trash).unwrap();
        assert_eq!(fs::read(&renamed).unwrap(), b"undo-copy-data");

        log.redo(&LinuxPlatform, &trash).unwrap();
        assert!(!renamed.exists());
        assert_eq!(trash.list_trash().unwrap().len(), 1);
    }
}
