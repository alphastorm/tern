//! User-facing Markdown from Antigravity's own successful writes.

use std::{
	fs::File,
	io::{self, Read as _},
	ops::Range,
	path::{Component, Path, PathBuf},
	sync::Arc,
};

use serde_json::Value;
use stencil_acp::acp;
use stencil_i18n::tr;
use stencil_markdown::edit::{model::Attrs, source};
use stencil_thread::{Builder, Qos, Wake};

use super::{Step, caller, directory, history::Record, tail, transcript_log, uuid};
use crate::model::{Tool, ToolStatus};

const LIMIT: usize = 1 << 20;

#[derive(Clone, Debug)]
pub struct Artifact {
	pub path:     PathBuf,
	pub feedback: bool,
	pub approved: bool,
	pub summary:  String,
	pub outline:  Option<Arc<Outline>>,
	pub revision: u64,
	pub answered: bool,
}

/// The revision the user read, in the chat that wrote it.
#[derive(Clone, Debug)]
pub struct ReviewTarget {
	pub session:  acp::SessionId,
	pub call:     String,
	pub revision: u64,
}

#[derive(Clone, Debug)]
pub struct ReviewReply {
	pub target:  ReviewTarget,
	pub approve: bool,
}

impl Artifact {
	pub fn from_tool(tool: &Tool) -> Option<Box<Self>> {
		if tool.status != ToolStatus::Done
			|| tool.parent.is_some()
			|| caller(&tool.id).is_some()
			|| !matches!(tool.given.as_deref(), Some("write_file" | "edit_file"))
		{
			return None;
		}
		let input = tool.raw_input.as_ref()?;
		let meta = input.get("ArtifactMetadata")?;
		if !meta.get("UserFacing")?.as_bool()? {
			return None;
		}
		let path = diff(tool)
			.map(|diff| diff.path.clone())
			.or_else(|| input.get("Path")?.as_str().map(PathBuf::from))
			.or_else(|| tool.locations.first().map(|location| location.path.clone()))?;
		let summary = meta
			.get("Summary")
			.and_then(Value::as_str)
			.unwrap_or_default();
		let outline = diff(tool)
			.and_then(|diff| bounded(&diff.new_text))
			.or_else(|| inline(tool))
			.map(Outline::parse);
		Some(Box::new(Self {
			path,
			feedback: meta.get("RequestFeedback").and_then(Value::as_bool) == Some(true),
			approved: false,
			summary: summary.trim().chars().take(512).collect(),
			outline,
			revision: 0,
			answered: false,
		}))
	}

	pub fn label(&self) -> std::borrow::Cow<'static, str> {
		if self.feedback {
			tr!("transcript.plan")
		} else {
			tr!("artifact.report")
		}
	}

	pub fn title(&self) -> &str {
		self
			.outline
			.as_ref()
			.and_then(|outline| outline.title.as_deref())
			.or_else(|| self.path.file_name()?.to_str())
			.unwrap_or_default()
	}
}

fn diff(tool: &Tool) -> Option<&acp::Diff> {
	tool.content.iter().find_map(|part| match part {
		acp::ToolCallContent::Diff(diff) => Some(diff),
		_ => None,
	})
}

fn bounded(text: &str) -> Option<&str> {
	(text.len() <= LIMIT).then_some(text)
}

/// An edit's log arguments are replacements. Its latest document comes from
/// the file, whether or not the live call carried a diff.
pub fn inline(tool: &Tool) -> Option<&str> {
	if tool.given.as_deref() != Some("write_file") {
		return None;
	}
	bounded(match diff(tool) {
		Some(diff) => &diff.new_text,
		None => tool.raw_input.as_ref()?.get("Content")?.as_str()?,
	})
}

#[derive(Debug)]
pub struct Outline {
	pub title:    Option<String>,
	pub lines:    usize,
	pub sections: Vec<Section>,
	title_line:   Range<usize>,
}

#[derive(Debug)]
pub struct Section {
	pub level:   u8,
	pub title:   String,
	pub heading: u32,
}

impl Outline {
	fn parse(text: &str) -> Arc<Self> {
		let parsed = source::parse(text);
		let mut title = None;
		let mut title_line = 0..0;
		let mut sections = Vec::new();
		let mut headings = 0;
		for (node, span) in parsed.doc.content().iter().zip(parsed.blocks) {
			let Attrs::Heading { level, setext } = node.attrs() else {
				node.descendants(&mut |node, _, _, _| {
					let heading = matches!(node.attrs(), Attrs::Heading { .. });
					headings += u32::from(heading);
					!heading
				});
				continue;
			};
			let end = span.end;
			if title.is_none() && *level == 1 && !*setext {
				title = Some(node.text_content());
				let suffix = &text[end..];
				let newline = if suffix.starts_with("\r\n") {
					2
				} else {
					usize::from(suffix.starts_with('\n'))
				};
				title_line = span.start..end + newline;
			} else {
				sections.push(Section {
					level:   *level,
					title:   node.text_content(),
					heading: headings,
				});
				headings += 1;
			}
		}
		Arc::new(Self { title, lines: text.lines().count(), sections, title_line })
	}

	pub fn body(&self, mut text: String) -> String {
		text.replace_range(self.title_line.clone(), "");
		text
	}
}

fn current(home: &Path, session: &str, path: &Path) -> Option<String> {
	let root = directory(home.to_owned(), &[".gemini", "antigravity-cli", "brain", session]).ok()?;
	let mut relative = path.strip_prefix(&root).ok()?.components();
	let Component::Normal(name) = relative.next_back()? else {
		return None;
	};
	let mut dir = root;
	for component in relative {
		let Component::Normal(name) = component else {
			return None;
		};
		dir.push(name);
		if !dir.symlink_metadata().ok()?.is_dir() {
			return None;
		}
	}
	let file = stencil_os::fs::open_no_follow(&dir.join(name), File::options().read(true)).ok()?;
	let meta = file.metadata().ok()?;
	if !meta.is_file() || meta.len() > LIMIT as u64 {
		return None;
	}
	let mut text = String::new();
	file.take(LIMIT as u64 + 1).read_to_string(&mut text).ok()?;
	(text.len() <= LIMIT).then_some(text)
}

pub type Opening = (u64, &'static str);

pub struct Reading {
	pub call:     String,
	pub revision: u64,
	pub opening:  Option<Opening>,
	pub document: Option<(Arc<Outline>, String)>,
}

/// A reader for one conversation. Dropping it also drops pending results.
pub struct Reader {
	request:     flume::Sender<(String, PathBuf, u64, Option<Opening>)>,
	pub results: flume::Receiver<Reading>,
}

impl Reader {
	pub fn start(home: PathBuf, session: String, wake: Wake) -> Option<Self> {
		if !uuid(&session) {
			return None;
		}
		let (request, work) = flume::unbounded::<(String, PathBuf, u64, Option<Opening>)>();
		let (send, results) = flume::bounded(1);
		Builder::new("acp-agy-documents", Qos::User)
			.spawn(move || {
				while let Ok((call, path, revision, opening)) = work.recv() {
					let document =
						current(&home, &session, &path).map(|text| (Outline::parse(&text), text));
					if send
						.send(Reading { call, revision, opening, document })
						.is_err()
					{
						break;
					}
					wake.wake();
				}
			})
			.ok()?;
		Some(Self { request, results })
	}

	pub fn read(&self, call: &str, artifact: &Artifact, opening: Option<Opening>) -> bool {
		self
			.request
			.send((call.to_owned(), artifact.path.clone(), artifact.revision, opening))
			.is_ok()
	}
}

#[derive(Debug)]
pub struct Logged {
	pub step: u64,
	pub tool: Tool,
}

/// Replay can omit tool calls. Only recover successful artifact writes, using
/// the result step's id from the same session's database.
#[expect(clippy::iter_with_drain, reason = "reuse the log batch on the next read")]
pub(super) fn logged(home: &Path, session: &str, records: &[Record]) -> io::Result<Vec<Logged>> {
	let root = directory(home.to_owned(), &[".gemini", "antigravity-cli"])?;
	let log = transcript_log(&root, session)?.symlink_metadata()?;
	let mut found = Vec::new();
	if !log.is_file() || log.len() > 64 << 20 {
		return Ok(found);
	}
	let mut offset = 0;
	let mut batch = Vec::new();
	let mut calls = stencil_hash::HashMap::default();
	while offset < log.len() {
		let more = match tail(&root, session, &mut offset, &mut batch) {
			Ok(more) => more,
			Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => false,
			Err(error) => return Err(error),
		};
		for record in batch.drain(..) {
			match record {
				Step::PlannerResponse { step_index, tool_calls, .. } => {
					calls.clear();
					for (offset, call) in tool_calls.into_iter().enumerate() {
						if matches!(call.name.as_str(), "write_file" | "edit_file")
							&& call
								.args
								.get("ArtifactMetadata")
								.and_then(|meta| meta.get("UserFacing"))
								.and_then(Value::as_bool)
								== Some(true)
							&& let Some(step) = step_index.checked_add(offset as u64 + 1)
						{
							calls.insert(step, call);
						}
					}
				},
				Step::Generic { step_index, status, .. } if status == "DONE" => {
					let Some(call) = calls.remove(&step_index) else {
						continue;
					};
					let Ok(at) = records.binary_search_by_key(&step_index, |step| step.index) else {
						continue;
					};
					let record = &records[at];
					if record.call.is_empty() {
						continue;
					}
					let mut tool = Tool::new(record.call.clone(), record.created);
					tool.given = Some(call.name);
					tool.raw_input = Some(Value::Object(call.args));
					tool.status = ToolStatus::Done;
					tool.artifact = Artifact::from_tool(&tool);
					if tool.artifact.is_some() {
						found.push(Logged { step: step_index, tool });
					}
				},
				_ => {},
			}
		}
		if !more {
			break;
		}
	}
	found.sort_by_key(|entry| entry.step);
	Ok(found)
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn artifact_title_and_contents_keep_the_preamble_and_code() {
		let text = "Preface\n\n- One\n- Two\n\n```\n# Example\n```\n\n# Ship `now`\n\n> ## \
		            Quoted\n\n## [Tests](x)\n### Later";
		let outline = Outline::parse(text);
		assert_eq!(outline.title.as_deref(), Some("Ship now"));
		let sections: Vec<_> = outline
			.sections
			.iter()
			.map(|s| (s.level, s.title.as_str(), s.heading))
			.collect();
		assert_eq!(sections, [(2, "Tests", 1), (3, "Later", 2)]);
		assert_eq!(outline.body(text.into()), text.replace("# Ship `now`\n", ""));
	}

	#[test]
	fn artifact_heading_ignores_front_matter_and_preserves_it_in_the_body() {
		let text =
			"---\r\n# This is a YAML comment\r\nname: Test\r\n...\r\n\r\n# Plan title\r\n\r\n## Steps";
		let outline = Outline::parse(text);
		assert_eq!(outline.title.as_deref(), Some("Plan title"));
		assert_eq!(outline.sections[0].heading, 0);
		assert_eq!(outline.body(text.into()), text.replace("# Plan title\r\n", ""));
	}

	#[test]
	fn artifact_reader_only_opens_bounded_regular_files_in_this_conversation() {
		let home = tempfile::tempdir().expect("home");
		let session = "00000000-0000-0000-0000-000000000001";
		let root = home
			.path()
			.join(".gemini/antigravity-cli/brain")
			.join(session);
		std::fs::create_dir_all(&root).expect("conversation directory");
		let file = root.join("plan.md");
		let read = |path: &Path| current(home.path(), session, path);
		std::fs::write(&file, "# Revised").expect("plan");
		assert_eq!(read(&file).as_deref(), Some("# Revised"));
		assert!(read(&root).is_none());
		assert!(read(&root.join("..").join(session).join("plan.md")).is_none());
		#[cfg(unix)]
		{
			let link = root.join("alias");
			std::os::unix::fs::symlink(&file, &link).expect("symlink");
			assert!(read(&link).is_none());
		}
		File::options()
			.write(true)
			.open(&file)
			.unwrap()
			.set_len(LIMIT as u64 + 1)
			.unwrap();
		assert!(read(&file).is_none());
	}
}
