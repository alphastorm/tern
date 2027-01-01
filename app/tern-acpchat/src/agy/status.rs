//! The status line the user set up for Antigravity's own interface
//! (`statusLine` in its settings), which agy doesn't run for other clients:
//! a shell command that gets the chat's state as JSON and prints a line.

use std::{
	path::Path,
	process::Command,
	time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::Value;
use stencil_thread::{Qos, Wake};

/// How long a run may take, and how many may fail in a row before it is left
/// alone, both as agy has it.
const TIMEOUT: Duration = Duration::from_secs(5);
const FAILURES: u8 = 30;
/// The most of its text that is shown.
const SHOWN: usize = 200;

/// Tells the command that Tern shows its line beside what the chat's bar has
/// already: the model, the mode, the folder and the plan's limits.
pub const MARK: &str = "TERN_STATUS_LINE";

/// The user's status line in one chat.
#[derive(Debug)]
pub struct StatusLine {
	command: String,
	/// The least time from one run to the next.
	every:   Duration,
	/// What the last run says, until the next may start.
	pending: Option<flume::Receiver<Option<String>>>,
	/// What it was told.
	told:    Value,
	failed:  u8,
	/// What it says.
	text:    String,
}

#[derive(Deserialize)]
struct Settings {
	#[serde(rename = "statusLine")]
	status_line: Setup,
}

#[derive(Deserialize)]
#[serde(default)]
struct Setup {
	#[serde(rename = "type")]
	kind:    String,
	command: String,
	enabled: bool,
}

impl Default for Setup {
	fn default() -> Self {
		Self { kind: "command".to_owned(), command: String::new(), enabled: true }
	}
}

impl StatusLine {
	/// The one set up in `home`, if any is.
	pub fn load(home: &Path) -> Option<Self> {
		let bytes = std::fs::read(super::settings(home)).ok()?;
		let Settings { status_line: Setup { kind, command, enabled } } =
			serde_json::from_slice(&bytes).ok()?;
		(enabled && kind == "command" && !command.trim().is_empty()).then_some(Self {
			command,
			every: Duration::from_secs(1),
			pending: None,
			told: Value::Null,
			failed: 0,
			text: String::new(),
		})
	}

	/// What it last said, empty for nothing.
	pub fn text(&self) -> &str {
		&self.text
	}

	/// Runs it in `cwd` if `state` has something new to tell it, unless the
	/// last run is too recent: `wake` comes again once the next may start.
	pub fn update(&mut self, state: impl FnOnce() -> Value, cwd: &Path, wake: Wake) {
		if self.pending.is_some() || self.failed >= FAILURES {
			return;
		}
		let state = state();
		if state == self.told {
			return;
		}
		let next = Instant::now() + self.every;
		let command = shell(&self.command, cwd);
		let input = state.to_string();
		self.told = state;
		let (tx, rx) = flume::bounded(1);
		self.pending = Some(rx);
		stencil_os::io(Qos::Utility).spawn(async move {
			let _ = tx.send(run(command, input).await);
			wake.wake();
			tokio::time::sleep_until(next.into()).await;
			drop(tx);
			wake.wake();
		});
	}

	/// Takes what the last run said; whether that changed the line.
	pub fn take(&mut self) -> bool {
		let Some(run) = &self.pending else {
			return false;
		};
		let changed = match run.try_recv() {
			Ok(Some(text)) => {
				self.failed = 0;
				let changed = text != self.text;
				self.text = text;
				changed
			},
			Ok(None) => {
				self.failed += 1;
				false
			},
			Err(_) => false,
		};
		// One wake can stand for both what a slow run said and its end.
		if run.is_disconnected() && run.is_empty() {
			self.pending = None;
		}
		changed
	}
}

fn shell(command: &str, cwd: &Path) -> Command {
	#[cfg(unix)]
	let mut shell = {
		let mut shell = Command::new("/bin/sh");
		shell.args(["-c", command]);
		shell
	};
	#[cfg(windows)]
	let mut shell = {
		use std::os::windows::process::CommandExt as _;
		let mut shell = Command::new("cmd");
		// The outer quotes are the ones `/s` takes off, whatever is inside.
		shell.raw_arg(format!("/s /c \"{command}\""));
		shell
	};
	shell.current_dir(cwd).env(MARK, "1");
	shell
}

async fn run(command: Command, input: String) -> Option<String> {
	let bytes = super::quota::answer(command, input.as_bytes(), TIMEOUT).await?;
	Some(plain(&String::from_utf8_lossy(&bytes)))
}

/// `text` as one line: without escape sequences, line breaks and the runs of
/// blanks that put a part at the terminal's other edge.
fn plain(text: &str) -> String {
	let mut bare = String::with_capacity(text.len());
	let mut chars = text.chars().peekable();
	while let Some(c) = chars.next() {
		if c != '\u{1b}' {
			bare.push(if c.is_control() { ' ' } else { c });
			continue;
		}
		match chars.next() {
			// CSI: parameters, then a final byte.
			Some('[') => {
				chars.by_ref().find(|c| ('\u{40}'..='\u{7e}').contains(c));
			},
			// OSC: up to BEL or ST.
			Some(']') => {
				while let Some(c) = chars.next() {
					if c == '\u{7}' || (c == '\u{1b}' && chars.next_if_eq(&'\\').is_some()) {
						break;
					}
				}
			},
			// Others: intermediate bytes, then a final one.
			Some('\u{20}'..='\u{2f}') => {
				chars.by_ref().find(|c| !('\u{20}'..='\u{2f}').contains(c));
			},
			_ => {},
		}
	}
	let mut line = String::with_capacity(bare.len());
	for word in bare.split_whitespace() {
		if !line.is_empty() {
			line.push(' ');
		}
		line.push_str(word);
	}
	line.truncate(line.floor_char_boundary(SHOWN));
	line
}

#[cfg(all(test, unix))]
mod tests {
	use serde_json::json;

	use super::*;

	/// A home whose settings have `status_line`.
	fn home(status_line: &Value) -> tempfile::TempDir {
		let home = tempfile::tempdir().expect("home");
		let file = super::super::settings(home.path());
		std::fs::create_dir_all(file.parent().expect("a folder")).expect("the folder");
		let settings = json!({"model": "gemini-4-neon", "statusLine": status_line});
		std::fs::write(file, settings.to_string()).expect("the settings");
		home
	}

	/// Tells `line` of `state`; whether it ran, and if that changed what it
	/// says.
	fn told(line: &mut StatusLine, state: &Value) -> Option<bool> {
		line.every = Duration::ZERO;
		let (tx, woken) = flume::unbounded();
		line.update(|| state.clone(), Path::new("/"), Wake::Channel(tx));
		line.pending.as_ref()?;
		// Both wakes are there before either is seen to.
		for _ in 0..2 {
			woken
				.recv_timeout(Duration::from_secs(20))
				.expect("the run ended");
		}
		let changed = line.take();
		assert!(line.pending.is_none(), "the next may start");
		Some(changed)
	}

	#[test]
	fn a_status_line_gets_the_chats_state_and_shows_as_one_plain_line() {
		// The text, its link and its second line; the folder it runs in.
		let command =
			"read -r state; printf '\\033[1;32m%s\\033[0m   \\033(B   \\033]8;;http://x\\033\\\\mem \
			 10\\033]8;;\\007\\n%s %s' \"$state\" \"$PWD\" \"$TERN_STATUS_LINE\"";
		let home = home(&json!({"type": "command", "command": command}));
		let mut line = StatusLine::load(home.path()).expect("a status line");
		assert_eq!(line.text(), "");
		let idle = json!({"agent_state": "idle"});
		assert_eq!(told(&mut line, &idle), Some(true));
		assert_eq!(line.text(), r#"{"agent_state":"idle"} mem 10 / 1"#);
		assert_eq!(told(&mut line, &idle), None, "nothing new");
		assert_eq!(told(&mut line, &json!({"agent_state": "working"})), Some(true));
		assert!(line.text().contains("working"), "{}", line.text());
	}

	#[test]
	fn a_status_line_that_fails_keeps_what_it_said_until_it_is_left_alone() {
		let home = home(&json!({"command": "read -r state; [ \"$state\" = 1 ] && echo fine"}));
		let mut line = StatusLine::load(home.path()).expect("a status line");
		assert_eq!(told(&mut line, &json!(1)), Some(true));
		assert_eq!(told(&mut line, &json!(2)), Some(false));
		assert_eq!((line.text(), line.failed), ("fine", 1));
		line.failed = FAILURES;
		line.update(|| unreachable!("it was given up"), Path::new("/"), Wake::Noop);
	}

	#[test]
	fn only_a_status_line_that_is_on_runs() {
		for off in [
			json!({"command": "echo hi", "enabled": false}),
			json!({"command": "echo hi", "type": "other"}),
			json!({"command": " "}),
			json!({"padding": 1}),
			json!(true),
		] {
			assert!(StatusLine::load(home(&off).path()).is_none(), "{off}");
		}
	}
}
