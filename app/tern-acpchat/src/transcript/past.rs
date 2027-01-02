//! Dates the turns an Antigravity chat replayed, which come without times or
//! token counts, from agy's own records of them.

use super::{Item, Loc, Slot, Transcript, slot_mut};
use crate::{
	agy::{
		artifact::{Artifact, Logged},
		history::{Kind, Record},
	},
	model::{Block, Entry, Tokens, Tool, Turn, TurnStatus},
};

impl Transcript {
	/// Gives the replayed prompts and turns of the open session the times and
	/// tokens in `records`, its steps in order. What was sent since stays as
	/// it is, and so does a turn that none of the records is of.
	///
	/// A prompt's replay doesn't say which step it was: it is the last one
	/// before the turn that answers it, whose replies and calls do.
	pub fn date_replay(&mut self, records: &[Record], artifacts: Vec<Logged>) {
		// The records after the turns dated so far.
		let mut rest = records;
		let mut artifacts = artifacts.into_iter().peekable();
		let mut asked = None;
		for index in self.session_start..self.items.len() {
			let Item { entry, rev, .. } = &mut self.items[index];
			match entry {
				Entry::User(user) if user.at > 0 => break,
				Entry::User(_) => asked = Some(index),
				Entry::Turn(turn) if replayed(turn) => {
					let Some(at) = rest.iter().position(|record| made(turn, record)) else {
						asked = None;
						continue;
					};
					let end = rest[at..]
						.iter()
						.position(|record| record.kind == Kind::Prompt)
						.map_or(rest.len(), |next| at + next);
					let prompt = last_prompt(&rest[..at]);
					let steps = &rest[prompt.unwrap_or(0)..end];
					date(turn, steps);
					*rev += 1;
					if let (Some(user), Some(prompt)) = (asked.take(), prompt) {
						self.date_prompt(user, rest[prompt].created);
					}
					let after = rest.get(end).map_or(u64::MAX, |next| next.index);
					while artifacts.peek().is_some_and(|entry| entry.step < after) {
						let Some(Logged { step, tool }) = artifacts.next() else {
							break;
						};
						if steps.first().is_some_and(|first| first.index <= step) {
							self.restore_artifact(index, tool);
						} else if !self.tools.contains_key(&tool.id) {
							self.unplaced_artifacts.push(tool);
						}
					}
					rest = &rest[end..];
				},
				_ => {},
			}
		}
		self.unplaced_artifacts.extend(
			artifacts
				.map(|entry| entry.tool)
				.filter(|tool| !self.tools.contains_key(&tool.id)),
		);
		// A last prompt that no replayed turn answers.
		if let Some(user) = asked {
			let answer = rest
				.iter()
				.position(|record| record.kind == Kind::Reply)
				.unwrap_or(rest.len());
			if let Some(prompt) = last_prompt(&rest[..answer]) {
				self.date_prompt(user, rest[prompt].created);
			}
		}
	}

	fn date_prompt(&mut self, index: usize, at: u64) {
		let item = &mut self.items[index];
		if let Entry::User(user) = &mut item.entry {
			user.at = at;
			item.rev += 1;
		}
	}

	/// Restore a missing write in its own turn without changing the replay's
	/// existing block indices.
	fn restore_artifact(&mut self, index: usize, tool: Tool) {
		let item = &mut self.items[index];
		let Entry::Turn(turn) = &mut item.entry else {
			return;
		};
		if let Some(loc) = self.tools.get(&tool.id) {
			if loc.entry == index
				&& matches!(loc.slot, Slot::Block(_))
				&& let Some(old) = slot_mut(turn, loc.slot)
			{
				old.started = tool.started;
				if old.artifact.is_none() && old.parent.is_none() {
					old.given = tool.given;
					old.raw_input = tool.raw_input;
					old.status = tool.status;
					old.artifact = Artifact::from_tool(old);
				}
				item.rev += 1;
			}
		} else {
			let slot = Slot::Block(turn.blocks.len());
			self
				.tools
				.insert(tool.id.clone(), Loc { entry: index, slot });
			turn.blocks.push(Block::Tool(Box::new(tool)));
			item.rev += 1;
		}
	}
}

fn last_prompt(records: &[Record]) -> Option<usize> {
	records
		.iter()
		.rposition(|record| record.kind == Kind::Prompt)
}

/// Whether `turn` came without its times, as a replay's do.
fn replayed(turn: &Turn) -> bool {
	turn.status == TurnStatus::Done && turn.took == Some(0) && turn.usage.is_none()
}

/// Whether `record` is of a reply or call in `turn`.
fn made(turn: &Turn, record: &Record) -> bool {
	let said = |id: &Option<String>| {
		id.as_deref()
			.and_then(|id| id.strip_prefix("step-")?.parse().ok())
			== Some(record.index)
	};
	// A thought keeps its id only on the turn, while it is the last block.
	said(&turn.message)
		|| turn.blocks.iter().any(|block| match block {
			Block::Text(_, id) => said(id),
			Block::Tool(tool) => tool.id == record.call,
			_ => false,
		})
}

/// Gives `turn` the time and tokens of `steps`: its prompt, then all that
/// followed until the next one.
fn date(turn: &mut Turn, steps: &[Record]) {
	let Some(started) = steps.first().map(|step| step.created) else {
		return;
	};
	let ended = steps.iter().map(|step| step.ended).max();
	turn.started = started;
	turn.took = ended.map(|ended| ended.saturating_sub(started));
	turn.first = steps.iter().find_map(|step| step.first);
	let usage: Tokens = steps.iter().map(|step| step.usage).sum();
	turn.usage = (usage.total > 0).then_some(usage);
}
