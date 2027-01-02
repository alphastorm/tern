//! Antigravity's document picker and the plan offered after a turn.

use std::cmp::Reverse;

use stencil_acp::acp;
use stencil_i18n::tr;

use super::{App, Ui};
use crate::{
	agy::artifact::{self, Artifact, Opening, Reader, Reading, ReviewReply, ReviewTarget},
	model::Tone,
	overlay::Feed,
	overlays::{
		picker::{ARTIFACTS, Picker},
		review::{PLAN, REPORT, Review},
	},
};

impl App {
	pub(super) fn artifact_call(&mut self, id: &str) {
		let Some(tool) = self.transcript.tool(id) else {
			return;
		};
		let mut artifact = Artifact::from_tool(tool);
		match (artifact.as_mut(), tool.artifact.as_ref()) {
			(Some(new), Some(old)) if new.path == old.path => {
				new.approved = old.approved;
				new.answered = old.answered;
			},
			(None, None) => return,
			_ => {},
		}
		if let Some(new) = &mut artifact {
			self.session.doc_rev += 1;
			new.revision = self.session.doc_rev;
		}
		let preview = artifact.as_ref().is_some_and(|doc| doc.outline.is_none())
			&& self.session.opening.is_none();
		self
			.transcript
			.with_tool(id, |tool| tool.artifact = artifact);
		if preview {
			self.read_artifact(id, None);
		}
	}

	pub(super) fn preview_artifacts(&mut self) {
		if !self.agy() {
			return;
		}
		let missing: Vec<_> = self
			.transcript
			.artifacts(false)
			.filter(|tool| {
				tool
					.artifact
					.as_ref()
					.is_some_and(|doc| doc.outline.is_none())
			})
			.map(|tool| tool.id.clone())
			.collect();
		for id in missing {
			self.read_artifact(&id, None);
		}
	}

	fn read_artifact(&mut self, id: &str, opening: Option<Opening>) -> bool {
		let shown = if self.session.kept.is_some() {
			&self.session.opening
		} else {
			&self.session.id
		};
		if self.session.artifacts.is_none()
			&& let (Some(home), Some(session)) = (&self.home, shown)
		{
			self.session.artifacts = Reader::start(home.clone(), session.0.to_string(), self.wake());
		}
		let Some(reader) = &self.session.artifacts else {
			return false;
		};
		let Some(artifact) = self
			.transcript
			.artifact_tool(id)
			.and_then(|tool| tool.artifact.as_ref())
		else {
			return false;
		};
		reader.read(id, artifact, opening)
	}

	pub(super) fn take_artifacts(&mut self) {
		let Some(reader) = &self.session.artifacts else {
			return;
		};
		for mut read in reader.results.try_iter() {
			let current = self
				.transcript
				.artifact_tool(&read.call)
				.and_then(|tool| tool.artifact.as_ref())
				.is_some_and(|doc| doc.revision == read.revision);
			if !current {
				read.document = None;
			} else if let Some((outline, _)) = &read.document {
				self.transcript.update_artifact(&read.call, |artifact| {
					artifact.outline = Some(outline.clone());
				});
				self.screen.dirty = true;
			}
			if let Some((opening, key)) = read.opening
				&& opening == self.session.doc_read
			{
				self.overlays.feed(key, Feed::Artifact(read));
				self.screen.dirty = true;
			}
		}
	}

	pub(super) fn artifacts(&mut self) {
		let mut rows: Vec<_> = self.transcript.artifacts(false).collect();
		rows.sort_by_key(|tool| Reverse(tool.started));
		let mut seen = std::collections::HashSet::new();
		let mut rows = rows
			.into_iter()
			.filter_map(|tool| Some((tool.id.as_str(), tool.artifact.as_deref()?)))
			.filter(|(_, doc)| seen.insert(doc.path.as_path()));
		match (rows.next(), rows.next()) {
			(Some(first), Some(second)) => self
				.overlays
				.open(Picker::artifacts([first, second].into_iter().chain(rows))),
			(Some((id, _)), None) => self.open_artifact(id.to_owned()),
			_ => {
				self.transcript.notice(Tone::Info, tr!("artifact.none"));
			},
		}
	}

	pub(super) fn open_artifact(&mut self, id: String) {
		let Some(tool) = self.transcript.artifact_tool(&id) else {
			return;
		};
		let Some(artifact) = &tool.artifact else {
			return;
		};
		let inline = artifact::inline(tool);
		let target = self
			.session
			.id
			.as_ref()
			.filter(|_| {
				!self.opening_session()
					&& !artifact.answered
					&& self
						.latest_plan(false)
						.is_some_and(|(latest, _)| latest == id)
			})
			.map(|session| ReviewTarget {
				session:  session.clone(),
				call:     id.clone(),
				revision: artifact.revision,
			});
		let key = if target.is_some() { PLAN } else { REPORT };
		let revision = artifact.revision;
		self.session.doc_read += 1;
		let opening = Some((self.session.doc_read, key));
		self
			.overlays
			.open(Review::new(id.clone(), artifact, inline, target));
		if inline.is_none() && !self.read_artifact(&id, opening) {
			self
				.overlays
				.feed(key, Feed::Artifact(Reading { call: id, revision, opening, document: None }));
		}
	}

	fn latest_plan(&self, live: bool) -> Option<(&str, &Artifact)> {
		let docs = || {
			self
				.transcript
				.artifacts(live)
				.filter_map(|tool| Some((tool.id.as_str(), tool.artifact.as_deref()?)))
		};
		let (id, plan) =
			docs().find(|(_, doc)| doc.feedback && doc.revision > self.session.review_at)?;
		let superseded = docs()
			.take_while(|(call, _)| *call != id)
			.any(|(_, doc)| doc.path == plan.path);
		(!superseded).then_some((id, plan))
	}

	pub(super) fn current_review(&self, target: &ReviewTarget) -> Option<&Artifact> {
		if self.session.id.as_ref() != Some(&target.session) || self.opening_session() {
			return None;
		}
		let (id, doc) = self.latest_plan(false)?;
		(id == target.call && doc.revision == target.revision).then_some(doc)
	}

	pub(super) fn finish_review(
		&mut self,
		ui: &mut Ui,
		target: ReviewTarget,
		comments: Option<String>,
	) {
		if !self
			.current_review(&target)
			.is_some_and(|doc| !doc.answered)
		{
			if let Some(text) = comments {
				self.keep_review_comments(text);
			}
			return;
		}
		let approve = comments.is_none();
		self.transcript.update_artifact(&target.call, |artifact| {
			artifact.answered = true;
			artifact.approved = approve;
		});
		let text = comments.unwrap_or_else(|| tr!("artifact.approval").into_owned());
		self.send_review(ui, text, ReviewReply { target, approve });
	}

	pub(super) fn keep_review_comments(&mut self, mut text: String) {
		if !self.draft.composer.text.is_empty() {
			text.push_str("\n\n");
			text.push_str(&self.draft.composer.text);
		}
		self.draft.composer.set(text, None);
	}

	pub(super) fn retain_review_on_switch(&mut self, session: &acp::SessionId) {
		if let Some(prompt) = self.sign_in.resend.take_if(|prompt| {
			prompt
				.review
				.as_ref()
				.is_some_and(|review| &review.target.session != session)
		}) && prompt.review.is_some_and(|review| !review.approve)
		{
			self.keep_review_comments(prompt.text);
		}
	}

	pub(super) fn review_plan(&mut self) {
		if !self.agy()
			|| self.opening_session()
			|| !self.overlays.is_empty()
			|| self.screen.child.is_some()
			|| !self.draft.composer.text.is_empty()
			|| !self.draft.composer.attachments().is_empty()
		{
			return;
		}
		if let Some((id, doc)) = self.latest_plan(true)
			&& !doc.answered
		{
			self.open_artifact(id.to_owned());
		}
	}

	pub(super) fn close_reviews(&mut self) {
		self.session.artifacts = None;
		for key in [PLAN, REPORT, ARTIFACTS] {
			self.overlays.close(key);
		}
	}

	pub(super) fn plan_open(&self) -> bool {
		self.overlays.contains(PLAN)
	}

	pub(super) fn review_open(&self) -> bool {
		self.plan_open() || self.overlays.contains(REPORT)
	}
}
