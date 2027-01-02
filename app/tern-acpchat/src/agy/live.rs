//! What commands print while they run. Over ACP Antigravity sends it when a
//! command has ended. One that takes longer goes to the background after some
//! seconds (`WaitMsBeforeAsync`, 10 in most calls), and from then on `agy`
//! writes what it prints to `tasks/task-<step>.log` of the conversation.

use std::{
	fs::{self, File},
	io::{self, Read as _, Seek as _, SeekFrom},
	path::{Path, PathBuf},
	sync::{Arc, Weak},
	thread,
	time::{Duration, SystemTime},
};

use flume::{Receiver, Sender};
use stencil_hash::HashMap;
use stencil_thread::{Builder, Qos, Wake};

use super::{directory, history, uuid};

/// How often the logs are looked at.
const LOOK: Duration = Duration::from_millis(500);
/// A log that was last written this long before the first look is of a command
/// that ended.
const OLD: Duration = Duration::from_mins(10);
/// The most of a log that is read at once. Of a longer piece its end counts.
const PIECE: u64 = 256 * 1024;

/// Follows the commands of one conversation until it is dropped.
pub(crate) struct Live {
	printed: Receiver<(String, String)>,
	_open:   Arc<()>,
}

impl Live {
	pub(crate) fn follow(home: &Path, session: &str, wake: Wake) -> Option<Self> {
		if !uuid(session) {
			return None;
		}
		let (tx, printed) = flume::unbounded();
		let open = Arc::new(());
		let (home, session, followed) = (home.to_owned(), session.to_owned(), Arc::downgrade(&open));
		Builder::new("acp-agy-live", Qos::Utility)
			.spawn(move || follow(&home, &session, &followed, &tx, &wake))
			.ok()?;
		Some(Self { printed, _open: open })
	}

	/// What was printed since the last call: each time the id of the tool call
	/// and a piece of its output.
	pub(crate) fn printed(&self) -> impl Iterator<Item = (String, String)> {
		self.printed.try_iter()
	}
}

/// How far the log of one command is read.
struct Log {
	call: String,
	read: u64,
}

fn follow(
	home: &Path,
	session: &str,
	followed: &Weak<()>,
	tx: &Sender<(String, String)>,
	wake: &Wake,
) {
	let begun = SystemTime::now();
	// By step; `None` for a command that isn't running any more.
	let mut logs: HashMap<u64, Option<Log>> = HashMap::default();
	while followed.strong_count() > 0 {
		let mut news = false;
		for (step, path) in tasks(home, session) {
			let log = match logs.get_mut(&step) {
				Some(None) => continue,
				Some(Some(log)) => log,
				None => {
					let old = path
						.metadata()
						.and_then(|meta| meta.modified())
						.is_ok_and(|at| begun.duration_since(at).is_ok_and(|age| age > OLD));
					let log = if old {
						None
					} else if let Some(call) = history::call(home, session, step) {
						Some(Log { call, read: 0 })
					} else {
						// agy hasn't stored the step yet.
						continue;
					};
					match logs.entry(step).or_insert(log) {
						Some(log) => log,
						None => continue,
					}
				},
			};
			match piece(&path, &mut log.read) {
				Ok(text) if text.is_empty() => {},
				Ok(text) => news |= tx.send((log.call.clone(), text)).is_ok(),
				Err(error) => {
					tracing::debug!(%error, "cannot read what a command of Antigravity prints");
				},
			}
		}
		if news {
			wake.wake();
		}
		thread::sleep(LOOK);
	}
}

/// The logs of conversation `session`, each with the step that ran the command.
fn tasks(home: &Path, session: &str) -> Vec<(u64, PathBuf)> {
	let parts = [".gemini", "antigravity-cli", "brain", session, ".system_generated", "tasks"];
	// There is no such folder before the first one.
	let Ok(entries) = directory(home.to_owned(), &parts).and_then(fs::read_dir) else {
		return Vec::new();
	};
	entries
		.flatten()
		.filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
		.filter_map(|entry| {
			let name = entry.file_name();
			let step = name.to_str()?.strip_prefix("task-")?.strip_suffix(".log")?;
			Some((step.parse().ok()?, entry.path()))
		})
		.collect()
}

/// What log `path` got after its first `read` bytes, without a character that
/// is only half there.
fn piece(path: &Path, read: &mut u64) -> io::Result<String> {
	let mut file = File::open(path)?;
	let size = file.metadata()?.len();
	if size <= *read {
		return Ok(String::new());
	}
	let from = (*read).max(size.saturating_sub(PIECE));
	file.seek(SeekFrom::Start(from))?;
	let mut bytes = Vec::new();
	file.take(size - from).read_to_end(&mut bytes)?;
	if let Err(error) = std::str::from_utf8(&bytes)
		&& error.error_len().is_none()
	{
		bytes.truncate(error.valid_up_to());
	}
	*read = from + bytes.len() as u64;
	Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
	use std::{io::Write as _, time::Instant};

	use super::*;

	#[test]
	fn a_non_uuid_session_cannot_start_a_live_log_worker() {
		let home = tempfile::tempdir().expect("home");
		let (tx, _) = flume::unbounded();
		assert!(Live::follow(home.path(), "not-a-uuid", Wake::Channel(tx)).is_none());
	}

	#[test]
	fn a_commands_log_is_read_as_it_grows() {
		let home = tempfile::tempdir().expect("home");
		history::tests::store(home.path());
		let brain = home
			.path()
			.join(".gemini/antigravity-cli/brain")
			.join(history::tests::SESSION);
		let (tx, woken) = flume::unbounded();
		let live =
			Live::follow(home.path(), history::tests::SESSION, Wake::Channel(tx)).expect("a thread");
		let next = || {
			let deadline = Instant::now() + Duration::from_secs(30);
			loop {
				woken.recv_deadline(deadline).expect("more output");
				let printed: Vec<_> = live.printed().collect();
				if !printed.is_empty() {
					return printed;
				}
			}
		};
		let tasks = brain.join(".system_generated/tasks");
		fs::create_dir_all(&tasks).expect("agy's folder");
		// Step 4 ran the call, 99 isn't stored.
		fs::write(tasks.join("task-99.log"), "nobody's").expect("a log");
		let mut log = File::create(tasks.join("task-4.log")).expect("a log");
		let euro = "€".as_bytes();
		log.write_all(b"one\r\n")
			.and_then(|()| log.write_all(&euro[..1]))
			.expect("a line");
		let call = "c71809f1-ae58-4aa7-826b-b88f827ffe80".to_owned();
		let mut first = next();
		if first[0].1 == "one" {
			first = next();
		}
		assert_eq!(first, [(call.clone(), "one\r\n".to_owned())]);
		log.write_all(&euro[1..])
			.and_then(|()| log.write_all(b"2\r\n"))
			.expect("the rest");
		let mut rest = String::new();
		while !rest.ends_with('\n') {
			for (of, text) in next() {
				assert_eq!(of, call);
				rest.push_str(&text);
			}
		}
		assert_eq!(rest, "€2\r\n");
	}

	#[test]
	fn a_long_piece_starts_at_its_end() {
		let dir = tempfile::tempdir().expect("a folder");
		let path = dir.path().join("task-1.log");
		fs::write(&path, format!("start{}end", "x".repeat(PIECE as usize))).expect("a log");
		let mut read = 0;
		let text = piece(&path, &mut read).expect("the log");
		assert!(text.len() as u64 == PIECE && text.ends_with("end"));
		assert_eq!(read, PIECE + 8);
		assert_eq!(piece(&path, &mut read).expect("the log"), "");
	}
}
