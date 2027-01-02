//! Read and annotate an Antigravity document with Tern's native plan roles.

use std::sync::Arc;

use stencil_i18n::tr;
use tern_sdk::{
	Key, Node,
	ui::{self, DocComment, DocJump},
	wire::ScrollBy,
};

use crate::{
	agy::artifact::{Artifact, Outline, ReviewTarget, Section},
	msg::Msg,
	overlay::{Action, Effect, Feed, Overlay, Step, item_key, moved, msg},
};

pub const PLAN: &str = "planReview";
pub const REPORT: &str = "report";

pub struct Review {
	call:         String,
	target:       Option<ReviewTarget>,
	key:          &'static str,
	filename:     String,
	document:     Option<(Arc<Outline>, String)>,
	failed:       bool,
	cursor:       usize,
	jump:         u64,
	comments:     Vec<DocComment>,
	next_comment: u64,
}

impl Review {
	pub fn new(
		call: String,
		artifact: &Artifact,
		inline: Option<&str>,
		target: Option<ReviewTarget>,
	) -> Self {
		let document = inline
			.zip(artifact.outline.as_ref())
			.map(|(text, outline)| (outline.clone(), outline.body(text.to_owned())));
		Self {
			call,
			key: if target.is_some() { PLAN } else { REPORT },
			target,
			filename: artifact
				.path
				.file_name()
				.and_then(|name| name.to_str())
				.unwrap_or_default()
				.to_owned(),
			document,
			failed: false,
			cursor: 0,
			jump: 0,
			comments: Vec::new(),
			next_comment: 0,
		}
	}

	fn sections(&self) -> &[Section] {
		self
			.document
			.as_ref()
			.map_or(&[], |(outline, _)| &outline.sections)
	}

	fn select(&mut self, index: usize) {
		if index < self.sections().len() {
			self.cursor = index;
			self.jump += 1;
		}
	}

	fn comment(&mut self, mut change: DocComment) {
		if change.id.is_empty() {
			if change.note.trim().is_empty() || change.quote.is_empty() {
				return;
			}
			self.next_comment += 1;
			change.id = format!("c{}", self.next_comment);
			let at = self.comments.partition_point(|note| note.at <= change.at);
			self.comments.insert(at, change);
		} else if let Some(at) = self.comments.iter().position(|note| note.id == change.id) {
			if change.note.trim().is_empty() {
				self.comments.remove(at);
			} else {
				self.comments[at].note = change.note;
			}
		}
	}

	fn send(&self) -> Step {
		let Some(target) = &self.target else {
			return Step::Stay;
		};
		if self.document.is_none() {
			return Step::Stay;
		}
		let comments = (!self.comments.is_empty()).then(|| {
			let mut prompt = tr!("artifact.revise").into_owned();
			for note in &self.comments {
				prompt.push('\n');
				for line in note.quote.lines() {
					prompt.push_str("\n> ");
					prompt.push_str(line);
				}
				prompt.push_str("\n\n");
				prompt.push_str(note.note.trim());
			}
			prompt
		});
		Step::Finish(Effect::Review(target.clone(), comments))
	}

	fn toc(&self, id: &str) -> Option<Node<Msg>> {
		let sections = self.sections();
		if sections.len() < 3 || !self.comments.is_empty() {
			return None;
		}
		let base = sections.iter().map(|section| section.level).min()?;
		let key = self.key;
		Some(
			ui::col()
				.key("sidebar")
				.shrink(0.0)
				.child(
					ui::list()
						.key("toc")
						.role("omp.plan.toc")
						.selected(format!("{id}.review.split.sidebar.toc.h{}", self.cursor))
						.on_select(move |item| msg(key, Action::Select(item.to_owned())))
						.on_activate(move |item| msg(key, Action::Activate(item.to_owned())))
						.children(sections.iter().enumerate().map(|(i, section)| {
							ui::item(section.title.as_str())
								.key(format!("h{i}"))
								.role(format!("omp.plan.toc.depth{}", (section.level - base).min(3)))
						})),
				)
				.into(),
		)
	}

	fn body(&self) -> Node<Msg> {
		let body = ui::col().key("body").role("omp.plan.body").grow(1.0);
		let Some((_, text)) = &self.document else {
			let note = if self.failed {
				tr!("artifact.unavailable")
			} else {
				tr!("artifact.reading")
			};
			return body
				.child(ui::text(ui::span(note).style("muted")).key("note"))
				.into();
		};
		let mut doc = ui::doc(text.as_str())
			.key("doc")
			.role("omp.plan.doc")
			.prop("noImages", true);
		if self.jump != 0
			&& let Some(section) = self.sections().get(self.cursor)
		{
			doc = doc.jump(DocJump::new(section.heading, self.jump));
		}
		if self.key == PLAN {
			doc = doc
				.comment(true)
				.comments(self.comments.clone())
				.on_comment(|event| {
					msg(
						PLAN,
						Action::Comment(DocComment {
							id:    event.comment.clone().unwrap_or_default(),
							quote: event.quote.clone().unwrap_or_default(),
							at:    event.at,
							note:  event.note.clone(),
						}),
					)
				})
				.on_uncomment(|id| msg(PLAN, Action::Comment(DocComment::new(id, "", ""))));
		}
		body.child(doc).into()
	}

	fn dock(&self) -> Node<Msg> {
		let mut dock = ui::row().key("dock").role("omp.plan.dock").align("center");
		if self.key == PLAN && self.document.is_some() {
			let action = if self.comments.is_empty() {
				tr!("artifact.approve")
			} else {
				tr!("artifact.send_comments")
			};
			dock = dock.child(
				ui::buttons()
					.key("approve")
					.role("omp.plan.approve")
					.variant("split")
					.child(
						ui::button(action.into_owned())
							.key("main")
							.variant("primary")
							.keys(["enter"])
							.on_click(msg(PLAN, Action::Act("send".into()))),
					),
			);
		}
		let (id, label) = if self.key == PLAN && !self.failed {
			("cancel", tr!("overlays_plan.cancel"))
		} else {
			("close", tr!("overlays_help.close"))
		};
		dock
			.child(ui::spacer().key("fill").grow(1.0))
			.child(
				ui::button(label.into_owned())
					.key(id)
					.role("omp.btn")
					.keys(["escape"])
					.on_click(msg(self.key, Action::Act("close".into()))),
			)
			.into()
	}
}

impl Overlay for Review {
	fn key(&self) -> &str {
		self.key
	}

	fn node(&self, id: &str) -> Node<Msg> {
		let title = self
			.document
			.as_ref()
			.and_then(|(outline, _)| outline.title.as_deref())
			.unwrap_or(&self.filename);
		let split = ui::row()
			.key("split")
			.gap("lg")
			.children(self.toc(id))
			.child(self.body());
		ui::overlay()
			.key(self.key)
			.role("omp.overlay.planReview")
			.size("lg")
			.anchor(ui::Anchor::Center)
			.modal(true)
			.head(title)
			.child(
				ui::col()
					.key("review")
					.role("agy.artifact.review")
					.gap("md")
					.child(split)
					.child(self.dock()),
			)
			.into()
	}

	fn key_press(&mut self, key: &Key) -> Step {
		if key.is("escape") {
			return Step::Close;
		}
		if key.is("enter") {
			return self.send();
		}
		if let Some(at) = moved(key, self.cursor, self.sections().len()) {
			self.select(at);
		}
		let by = match key.name.as_str() {
			"page_up" => ScrollBy::PageUp,
			"page_down" => ScrollBy::PageDown,
			_ => return Step::Stay,
		};
		Step::Run(Effect::Scroll(format!("layer.{}.review.split.body.doc", self.key), by))
	}

	fn action(&mut self, action: Action) -> Step {
		match action {
			Action::Act(act) if act == "close" => return Step::Close,
			Action::Act(act) if act == "send" => return self.send(),
			Action::Comment(note) if self.key == PLAN && self.document.is_some() => self.comment(note),
			Action::Select(item) | Action::Activate(item) => {
				if let Some(at) = item_key(&item)
					.strip_prefix('h')
					.and_then(|at| at.parse().ok())
				{
					self.select(at);
				}
			},
			_ => {},
		}
		Step::Stay
	}

	fn feed(&mut self, feed: Feed) {
		if let Feed::Artifact(read) = feed
			&& read.call == self.call
		{
			self.failed = read.document.is_none();
			if let Some((outline, text)) = read.document {
				let text = outline.body(text);
				self.document = Some((outline, text));
			}
		}
	}
}
