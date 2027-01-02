//! `/btw`: a side question, answered in a note while the chat goes on.
//!
//! No agent takes one over ACP, so the chat does what Antigravity's own `/btw`
//! does: it forks the open session (`session/fork`), gives the fork the
//! session's settings, asks there and closes it. The open session never hears
//! of the question. The note can't show sheets, so what the fork asks the user
//! is declined.

use std::{
	borrow::Cow,
	fs, io,
	path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use stencil_acp::{RpcError, acp, registry};
use tern_sdk::wire;

use super::{
	App, Ui, params,
	prompts::{decoded_len, slash},
	requests::{Pending, Scope, Waiting},
};
use crate::{
	model::{Aside, AsideStatus, Entry, SideTurn, Tone, ToolStatus, assistant_only, offer},
	osc, prompt,
	sessions::Index,
	transcript::{MEDIA_MAX, media_size},
	view::{AsideAction, dock::Promotion},
};

/// What the fork is told ahead of the question and any previous side turns.
const PREFACE: &str =
	"The next message is a side question about the conversation so far. The main conversation goes \
	 on without you, so don't continue its work. Answer in one reply, and quickly: at once where \
	 the conversation has the answer, else with as few reads or searches as settle it. Unless the \
	 question asks for it, don't edit files, change anything else, or start subagents or \
	 background tasks. Tool calls that need approval are denied.\n\nIf the message, or a part of \
	 it, is a request, correction or constraint for the main conversation rather than a question \
	 to you, answer it briefly and end with one `<inject>…</inject>` around only that part, in the \
	 user's own words; write `<inject/>` if the whole message is one. The user then decides \
	 whether to send it: never say that it was sent or is being done. Otherwise don't write that \
	 tag.";

const STEER: &str = "Take this /btw side conversation into account:\n\n";

/// The request of a side question that is out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Step {
	/// `session/fork`.
	Fork,
	/// `session/set_config_option`, a setting the fork didn't take over.
	Configure,
	/// `session/prompt`.
	Ask,
}

/// A side question asked in this chat. Kept once it ended: what its fork
/// still sends is recognized and dropped.
pub(super) struct Run {
	/// Its note's entry id, shared by every follow-up.
	note:       u64,
	/// The fork, once made.
	fork:       Option<acp::SessionId>,
	/// The prompt, until it is sent.
	prompt:     Vec<acp::ContentBlock>,
	/// The settings given to the fork, each once.
	configured: Vec<acp::SessionConfigId>,
	/// It was answered, failed or stopped.
	ended:      bool,
}

/// Only the finished turns of a side conversation are kept.
#[derive(Serialize, Deserialize)]
struct KeptAside<'a> {
	id:    acp::SessionId,
	after: usize,
	turns: Cow<'a, [SideTurn]>,
}

fn read_asides(path: &Path) -> io::Result<Vec<KeptAside<'static>>> {
	match fs::read(path) {
		Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
		Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
		Err(err) => Err(err),
	}
}

/// Serializes writes (including deletion) across panes.
fn lock_asides(path: &Path) -> io::Result<fs::File> {
	let dir = path.parent().expect("side chats have a state directory");
	fs::create_dir_all(dir)?;
	let lock = fs::OpenOptions::new()
		.create(true)
		.truncate(false)
		.write(true)
		.open(dir.join(".lock"))?;
	lock.lock()?;
	Ok(lock)
}

/// The first setting of `open` that `fork` has at another value, other than
/// those `configured`.
fn unlike(
	open: &[acp::SessionConfigOption],
	fork: &[acp::SessionConfigOption],
	configured: &[acp::SessionConfigId],
) -> Option<(acp::SessionConfigId, acp::SessionConfigOptionValue)> {
	open
		.iter()
		.filter(|option| !configured.contains(&option.id))
		.find_map(|option| {
			let theirs = fork.iter().find(|o| o.id == option.id)?;
			let value = match (&option.kind, &theirs.kind) {
				(acp::SessionConfigKind::Select(a), acp::SessionConfigKind::Select(b))
					if a.current_value != b.current_value =>
				{
					acp::SessionConfigOptionValue::value_id(a.current_value.clone())
				},
				(acp::SessionConfigKind::Boolean(a), acp::SessionConfigKind::Boolean(b))
					if a.current_value != b.current_value =>
				{
					acp::SessionConfigOptionValue::Boolean { value: a.current_value }
				},
				_ => return None,
			};
			Some((option.id.clone(), value))
		})
}

impl App {
	/// `/btw question`: asks `question` in a fork of the open session, or
	/// says why it can't. On its own `/btw` resumes the latest side chat.
	pub(super) fn ask_aside(&mut self, ui: &mut Ui, question: &str) {
		if question.is_empty() {
			let latest = self.transcript.asides().next_back().map(|(note, _)| note);
			if let Some(note) = latest {
				self.talk_to(Some(note));
				self.render(ui);
				if let Err(err) = ui
					.tern
					.reveal(ui.sf, &format!("main.e{note}"), wire::RevealAt::Start)
				{
					tracing::warn!(%err, "scrolling to a side conversation failed");
				}
			} else {
				self
					.transcript
					.notice(Tone::Info, stencil_i18n::tr!("app_btw.usage"));
			}
			return;
		}
		self.ask_on_the_side(None, question);
	}

	/// The composer is aimed at a note, but its current turn must finish
	/// before this draft can go anywhere.
	pub(super) fn hold_side_draft(&self, text: &str) -> bool {
		let text = text.trim();
		self.side_target().is_some_and(|(_, aside)| {
			!text.starts_with('?')
				&& !slash(text).is_some_and(|(name, arg)| self.takes_local(name, arg))
				&& (aside.status == AsideStatus::Live
					|| text.is_empty() && self.draft.composer.attachments().is_empty())
		})
	}

	/// Sends a follow-up to the selected note, never to the main chat.
	pub(super) fn follow_up(&mut self, question: &str) -> bool {
		let Some((note, aside)) = self.side_target() else {
			return false;
		};
		if aside.status != AsideStatus::Live {
			self.ask_on_the_side(Some(note), question);
		}
		true
	}

	fn side_target(&self) -> Option<(u64, &Aside)> {
		let note = self.draft.side?;
		self.transcript.aside(note).map(|aside| (note, aside))
	}

	/// Starts a new note or a fresh fork for a follow-up in the same note.
	fn ask_on_the_side(&mut self, note: Option<u64>, question: &str) {
		let session = self
			.session
			.id
			.clone()
			.filter(|_| self.agent.client.is_some() && !self.opening_session());
		let Some(session) = session else {
			let reason = stencil_i18n::tr!("app_input.no_session_to_fork_yet");
			self
				.transcript
				.notice(Tone::Warning, stencil_i18n::tr!("app_btw.unavailable", reason = &*reason));
			return;
		};
		if !self.agent.can_fork() {
			let reason = stencil_i18n::tr!("app_input.can_t_fork_sessions", agent = self.name());
			self
				.transcript
				.notice(Tone::Warning, stencil_i18n::tr!("app_btw.unavailable", reason = &*reason));
			return;
		}
		let attachments = self.draft.composer.take_attachments();
		let mut built = self.build(question, attachments);
		let aside = note.and_then(|note| self.transcript.aside(note));
		let earlier = aside.map(Aside::text);
		let turn = SideTurn {
			question: question.to_owned(),
			images: built
				.blocks
				.iter()
				.filter_map(|block| match block {
					acp::ContentBlock::Image(image) => Some(image.clone()),
					_ => None,
				})
				.collect(),
			..SideTurn::default()
		};
		let preface = match earlier.filter(|earlier| !earlier.is_empty()) {
			Some(earlier) => format!("{PREFACE}\n\nThe side conversation so far:\n\n{earlier}"),
			None => PREFACE.to_owned(),
		};
		let preface = acp::TextContent::new(preface)
			.annotations(acp::Annotations::new().audience(vec![acp::Role::Assistant]));
		built.blocks.insert(0, acp::ContentBlock::Text(preface));
		let mut history = self.earlier_messages(&built);
		if let Some(aside) = aside {
			self.carry_side_images(aside, &built, &mut history);
		}
		built.blocks.splice(0..0, history);
		let note = if let Some(note) = note {
			self
				.transcript
				.with_aside(note, |aside| aside.follow_up(turn));
			note
		} else {
			self.transcript.push_aside(turn)
		};
		let run = self.asides.len();
		self.asides.push(Run {
			note,
			fork: None,
			prompt: built.blocks,
			configured: Vec::new(),
			ended: false,
		});
		let request = self.fork_request(session, None);
		self.request(acp::AGENT_METHOD_NAMES.session_fork, &request, Pending::Aside {
			run,
			step: Step::Fork,
		});
	}

	/// Retain as many earlier screenshots as will fit, without displacing
	/// images attached now or those carried from the main chat.
	fn carry_side_images(
		&self,
		aside: &Aside,
		new: &prompt::Prompt,
		history: &mut Vec<acp::ContentBlock>,
	) {
		if !self
			.agent
			.caps()
			.is_some_and(|caps| caps.prompt_capabilities.image)
		{
			return;
		}
		let limits = &self.agent.images;
		let mut count = new.images.len()
			+ history
				.iter()
				.filter(|block| matches!(block, acp::ContentBlock::Image(_)))
				.count();
		let mut room = MEDIA_MAX.saturating_sub(history.iter().map(media_size).sum());
		let mut kept = Vec::new();
		for image in aside
			.turns
			.iter()
			.rev()
			.flat_map(|turn| turn.images.iter().rev())
		{
			if limits.max_images.is_some_and(|max| count >= max) {
				break;
			}
			if limits
				.max_bytes
				.is_none_or(|max| decoded_len(&image.data) <= max)
				&& let Some(left) = room.checked_sub(image.data.len())
			{
				kept.push(image);
				count += 1;
				room = left;
			}
		}
		history.extend(
			kept
				.into_iter()
				.rev()
				.map(|image| acp::ContentBlock::Image(image.clone())),
		);
	}

	/// The run still answering, not a previous turn in the same note.
	fn running_aside(&mut self, run: usize) -> Option<&mut Run> {
		self.asides.get_mut(run).filter(|run| !run.ended)
	}

	/// The agent answered `step` of a side turn.
	pub(super) fn aside_answered(&mut self, run: usize, step: Step, result: Value) {
		let next = match step {
			Step::Fork => serde_json::from_value::<acp::ForkSessionResponse>(result).map(|fork| {
				self.aside_forked(run, fork.session_id);
				Some(fork.config_options.unwrap_or_default())
			}),
			Step::Configure => serde_json::from_value::<acp::SetSessionConfigOptionResponse>(result)
				.map(|set| Some(set.config_options)),
			Step::Ask => {
				let status = match result.get("stopReason").and_then(Value::as_str) {
					Some("cancelled") => AsideStatus::Stopped,
					_ => AsideStatus::Done,
				};
				self.end_aside(run, status);
				Ok(None)
			},
		};
		match next {
			Ok(Some(config)) => self.advance_aside(run, &config),
			Ok(None) => {},
			Err(err) => self.end_aside(run, AsideStatus::Failed(err.to_string())),
		}
	}

	/// The agent refused `step` of a side turn.
	pub(super) fn aside_refused(&mut self, run: usize, step: Step, err: RpcError) {
		tracing::debug!(?step, code = err.code, message = %err.message, "a side question failed");
		let status = match step {
			// Antigravity won't fork a session that has run subagents, for one.
			Step::Fork => AsideStatus::Failed(stencil_i18n::tr!(
				"app_btw.unavailable",
				reason = err.message.as_str()
			)),
			Step::Configure | Step::Ask => AsideStatus::Failed(err.message),
		};
		self.end_aside(run, status);
	}

	/// Session `fork` was made for a side turn; it closes again when
	/// the question was stopped meanwhile. The agent may keep and list it, so
	/// its id is recorded for [`App::without_asides`].
	fn aside_forked(&mut self, run: usize, fork: acp::SessionId) {
		let recorded =
			self
				.aside_index()
				.touch(&fork.0, &self.launch.cwd, None, jiff::Timestamp::now());
		if let Err(err) = recorded {
			tracing::warn!(%err, "recording a side question's session failed");
		}
		let Some(run) = self.asides.get_mut(run) else {
			return;
		};
		run.fork = Some(fork.clone());
		if run.ended {
			self.close_session(fork);
		} else {
			self.transcript.with_aside(run.note, |aside| {
				aside.id.get_or_insert(fork);
			});
		}
	}

	/// Gives this side turn's fork, whose settings are `config`, the
	/// next one the open session has otherwise; asks once they agree.
	fn advance_aside(&mut self, run: usize, config: &[acp::SessionConfigOption]) {
		let Some(asked) = self.asides.get_mut(run).filter(|run| !run.ended) else {
			return;
		};
		let Some(fork) = asked.fork.clone() else {
			return;
		};
		if let Some((id, value)) = unlike(&self.transcript.session.config, config, &asked.configured)
		{
			asked.configured.push(id.clone());
			let request = acp::SetSessionConfigOptionRequest::new(fork, id, value);
			self.request(
				acp::AGENT_METHOD_NAMES.session_set_config_option,
				&request,
				Pending::Aside { run, step: Step::Configure },
			);
			return;
		}
		let request = acp::PromptRequest::new(fork, std::mem::take(&mut asked.prompt));
		self.request(acp::AGENT_METHOD_NAMES.session_prompt, &request, Pending::Aside {
			run,
			step: Step::Ask,
		});
	}

	/// A side turn ended as `status`: its note says so and its fork
	/// closes. Nothing when it ended before.
	pub(super) fn end_aside(&mut self, run: usize, status: AsideStatus) {
		let Some(run) = self.running_aside(run) else {
			return;
		};
		run.ended = true;
		run.prompt = Vec::new();
		let (note, fork) = (run.note, run.fork.clone());
		self.transcript.with_aside(note, |aside| {
			aside.status = status;
			aside.call = None;
		});
		self.keep_aside(note);
		if let Some(fork) = fork {
			self.close_session(fork);
		}
	}

	/// Stops a side turn if it runs.
	fn stop_aside(&mut self, run: usize) {
		let fork = self.running_aside(run).and_then(|run| run.fork.clone());
		if let (Some(fork), Some(client)) = (fork, &self.agent.client) {
			client.notify(acp::AGENT_METHOD_NAMES.session_cancel, &acp::CancelNotification::new(fork));
		}
		self.end_aside(run, AsideStatus::Stopped);
	}

	/// Stops the side questions running (Esc with no turn, the chat moving to
	/// another session, the agent gone); whether any ran.
	pub(super) fn stop_asides(&mut self) -> bool {
		let mut stopped = false;
		for run in 0..self.asides.len() {
			if !self.asides[run].ended {
				self.stop_aside(run);
				stopped = true;
			}
		}
		stopped
	}

	/// What the user did to the side conversation.
	pub(super) fn aside_action(&mut self, ui: &mut Ui, note: u64, action: AsideAction) {
		let Some(aside) = self.transcript.aside(note) else {
			return;
		};
		match action {
			AsideAction::Copy => {
				let turn = aside.latest();
				if let Some([answer, pass]) = offer(&turn.answer, &turn.question) {
					let text = if answer.is_empty() {
						Cow::Borrowed(pass)
					} else {
						Cow::Owned(format!("{answer}\n\n{pass}"))
					};
					ui.raw(&osc::copy(&text));
				} else {
					ui.raw(&osc::copy(turn.answer.trim()));
				}
			},
			AsideAction::CopyAll => ui.raw(&osc::copy(&aside.text())),
			AsideAction::Talk => {
				if self.transcript.asides().any(|(id, _)| id == note) {
					self.talk_to(Some(note));
				}
			},
			AsideAction::Steer | AsideAction::Pass
				if aside.status != AsideStatus::Live
					&& !aside.latest().sent
					&& !self.opening_session()
					&& !aside.read_only =>
			{
				let Some(session) = self.session.id.clone() else {
					return;
				};
				let turn = aside.latest();
				let text = match action {
					AsideAction::Steer if !turn.answer.trim().is_empty() => {
						format!("{STEER}{}", aside.text())
					},
					AsideAction::Pass => {
						let Some([_, pass]) = offer(&turn.answer, &turn.question) else {
							return;
						};
						pass.to_owned()
					},
					_ => return,
				};
				let promotion = Promotion { session, note, turn: aside.turns.len() - 1 };
				self.talk_to(None);
				self.submit_promotion(ui, text, promotion);
			},
			AsideAction::Steer | AsideAction::Pass => {},
			AsideAction::Stop => {
				if let Some(run) = self
					.asides
					.iter()
					.rposition(|run| run.note == note && !run.ended)
				{
					self.stop_aside(run);
				}
			},
			AsideAction::Fold(folded) => {
				if folded && self.draft.side == Some(note) {
					self.talk_to(None);
				}
				self
					.transcript
					.with_aside(note, |aside| aside.folded = folded);
			},
		}
	}

	/// The promoted turn is on its way to the main ACP session.
	pub(super) fn aside_sent(&mut self, promotion: Option<&Promotion>) {
		if let Some(promotion) = promotion {
			self.transcript.with_aside(promotion.note, |aside| {
				aside.turns[promotion.turn].sent = true;
			});
			self.keep_aside(promotion.note);
		}
	}

	/// Aims the composer at `note` or returns it to the main chat.
	pub(super) fn talk_to(&mut self, note: Option<u64>) -> bool {
		if self.draft.side == note {
			return false;
		}
		if let Some(before) = std::mem::replace(&mut self.draft.side, note) {
			self
				.transcript
				.with_aside(before, |aside| aside.active = false);
		}
		if let Some(note) = note {
			self.transcript.with_aside(note, |aside| {
				aside.active = true;
				aside.folded = false;
			});
		}
		true
	}

	fn aside_notes(&self, id: &acp::SessionId) -> Option<PathBuf> {
		let plain = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
		(self.antigravity() && id.0.chars().all(plain)).then(|| {
			self
				.launch
				.state_dir
				.join("btw/side-chats")
				.join(format!("chat-{}.json", id.0))
		})
	}

	fn edit_kept_asides<'a>(&'a self, edit: impl FnOnce(&mut Vec<KeptAside<'a>>) -> bool) {
		let Some(path) = self.session.id.as_ref().and_then(|id| self.aside_notes(id)) else {
			return;
		};
		let written = (|| -> io::Result<()> {
			let _lock = lock_asides(&path)?;
			let mut notes: Vec<KeptAside<'a>> = read_asides(&path)?;
			if edit(&mut notes) {
				notes.sort_by_key(|note| note.after);
				registry::write_atomic(&path, &serde_json::to_vec(&notes)?)?;
			}
			Ok(())
		})();
		if let Err(err) = written {
			tracing::warn!(%err, "keeping side conversations failed");
		}
	}

	/// Saves only the changed card, without overwriting cards from other panes.
	fn keep_aside(&self, entry: u64) {
		let mut following = self.transcript.asides();
		let Some((_, aside)) = following.find(|(id, _)| *id == entry) else {
			return;
		};
		let turns =
			&aside.turns[..aside.turns.len() - usize::from(aside.status == AsideStatus::Live)];
		let Some(id) = aside
			.id
			.as_ref()
			.filter(|_| turns.iter().any(|turn| !turn.answer.trim().is_empty()))
		else {
			return;
		};
		let saved = KeptAside { id: id.clone(), after: aside.after, turns: Cow::Borrowed(turns) };
		self.edit_kept_asides(|notes| {
			if let Some(note) = notes.iter_mut().find(|note| note.id == *id) {
				*note = saved;
			} else {
				let next = following
					.filter_map(|(_, aside)| aside.id.as_ref())
					.find_map(|id| notes.iter().position(|note| note.id == *id));
				notes.insert(next.unwrap_or(notes.len()), saved);
			}
			true
		});
	}

	/// An inserted steer moved these cards; update their placement without
	/// replacing their turns.
	pub(super) fn keep_aside_anchors(&self, from: usize) {
		self.edit_kept_asides(|notes| {
			let mut changed = false;
			for item in &self.transcript.items()[from..] {
				if let Entry::Aside(aside) = &item.entry
					&& let Some(id) = &aside.id
					&& let Some(note) = notes.iter_mut().find(|note| note.id == *id)
					&& note.after != aside.after
				{
					note.after = aside.after;
					changed = true;
				}
			}
			changed
		});
	}

	/// Removes a deleted session's side conversations.
	pub(super) fn drop_side_chats(&self, id: &acp::SessionId) {
		if let Some(path) = self.aside_notes(id)
			&& let Err(err) = lock_asides(&path).and_then(|_lock| fs::remove_file(path))
			&& err.kind() != io::ErrorKind::NotFound
		{
			tracing::warn!(%err, "removing side conversations failed");
		}
	}

	/// Shows a loaded chat's side conversations where they began, folded.
	pub(super) fn show_kept_asides(&mut self) {
		let Some(path) = self.session.id.as_ref().and_then(|id| self.aside_notes(id)) else {
			return;
		};
		let notes = match read_asides(&path) {
			Ok(notes) => notes,
			Err(err) => {
				tracing::warn!(%err, "reading side conversations failed");
				return;
			},
		};
		self
			.transcript
			.place_asides(
				notes
					.into_iter()
					.filter(|note| !note.turns.is_empty())
					.map(|note| Aside {
						id:        Some(note.id),
						after:     note.after,
						turns:     note.turns.into_owned(),
						call:      None,
						split:     false,
						status:    AsideStatus::Done,
						folded:    true,
						active:    false,
						read_only: false,
					}),
			);
	}

	/// Whether `session` is a side question's fork.
	pub(super) fn is_aside(&self, session: &acp::SessionId) -> bool {
		self
			.asides
			.iter()
			.any(|run| run.fork.as_ref() == Some(session))
	}

	/// A side question's fork sent `update`: its text and the call it runs
	/// show in the note.
	pub(super) fn aside_update(&mut self, note: acp::SessionNotification) {
		let Some(entry) = self
			.asides
			.iter()
			.find(|run| !run.ended && run.fork.as_ref() == Some(&note.session_id))
			.map(|run| run.note)
		else {
			return;
		};
		match note.update {
			acp::SessionUpdate::AgentMessageChunk(chunk) if !assistant_only(&chunk.content) => {
				if let acp::ContentBlock::Text(text) = chunk.content {
					self
						.transcript
						.with_aside(entry, |aside| aside.say(&text.text));
				}
			},
			acp::SessionUpdate::AgentThoughtChunk(chunk) if !assistant_only(&chunk.content) => {
				if let acp::ContentBlock::Text(text) = chunk.content {
					self.transcript.with_aside(entry, |aside| {
						aside.latest_mut().thought.push_str(&text.text);
					});
				}
			},
			acp::SessionUpdate::ToolCall(call) => {
				let settled = ToolStatus::from_acp(call.status).settled();
				self.transcript.with_aside(entry, |aside| {
					aside.split = true;
					aside.call = (!settled).then(|| (call.tool_call_id.0.to_string(), call.title));
				});
			},
			acp::SessionUpdate::ToolCallUpdate(update) => {
				let settled = update
					.fields
					.status
					.is_some_and(|s| ToolStatus::from_acp(s).settled());
				self.transcript.with_aside(entry, |aside| {
					let Some((_, title)) = aside
						.call
						.as_mut()
						.filter(|(id, _)| **id == *update.tool_call_id.0)
					else {
						return;
					};
					if settled {
						aside.call = None;
					} else if let Some(new) = update.fields.title {
						*title = new;
					}
				});
			},
			_ => {},
		}
	}

	/// Agent request `waiting` waits for its sheet, unless a side question's
	/// fork asks: that is declined at once, as in Antigravity's own `/btw`.
	pub(super) fn agent_asks(&mut self, waiting: Waiting) {
		let ours = match waiting.scope() {
			Scope::Call { session, .. } => self.is_aside(&session),
			Scope::Session(session) => self.is_aside(&acp::SessionId::new(session)),
			Scope::Request(id) => self
				.requests
				.ids(|p| matches!(p, Pending::Aside { .. }))
				.contains(&id),
			Scope::Turn | Scope::Unscoped => false,
		};
		if !ours {
			return self.requests.wait(waiting);
		}
		let answer = if let Waiting::Permission(_, request) = &waiting {
			let reject = request
				.options
				.iter()
				.find(|option| option.kind == acp::PermissionOptionKind::RejectOnce);
			let outcome = reject.map_or(acp::RequestPermissionOutcome::Cancelled, |option| {
				acp::RequestPermissionOutcome::Selected(acp::SelectedPermissionOutcome::new(
					option.option_id.clone(),
				))
			});
			params(&acp::RequestPermissionResponse::new(outcome))
		} else {
			params(&acp::CreateElicitationResponse::new(acp::ElicitationAction::Decline))
		};
		if let Some(client) = &self.agent.client {
			client.respond(waiting.id().clone(), Ok(answer));
		}
	}

	/// The sessions side questions were asked in, by any chat with this agent.
	fn aside_index(&self) -> Index {
		Index::open(&self.launch.state_dir.join("btw"), &self.launch.agent.id)
	}

	/// The `sessions` the agent listed that aren't side questions' forks: the
	/// picker doesn't offer those, and `--continue` doesn't open one.
	pub(super) fn without_asides(
		&self,
		mut sessions: Vec<acp::SessionInfo>,
	) -> Vec<acp::SessionInfo> {
		if self.antigravity() {
			let asides = self.aside_index();
			sessions.retain(|session| !asides.holds(&session.session_id.0));
		}
		sessions
	}
}
