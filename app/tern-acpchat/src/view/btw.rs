//! A side conversation in omp's `/btw` roles: `btw` and the first question
//! above the answers, or a one-line disclosure when folded.

use tern_sdk::ui::{self, Actions, MenuItem, Node, Span};

use super::{Action, AsideAction};
use crate::{
	model::{Aside, AsideStatus, SideTurn, offer},
	msg::Msg,
};

/// An action in the note's menus, also shown in its header if it has an icon.
struct Tool {
	/// Its action name.
	act:    &'static str,
	/// Its icon.
	icon:   Option<&'static str>,
	/// Its name.
	label:  String,
	/// What it does.
	action: AsideAction,
}

impl Tool {
	/// What `aside`'s note offers.
	fn all(aside: &Aside) -> Vec<Self> {
		let mut tools = Vec::with_capacity(5);
		let mut add = |act, icon, label: std::borrow::Cow<'static, str>, action| {
			tools.push(Self { act, icon, label: label.into_owned(), action });
		};
		let answered = !aside.latest().answer.trim().is_empty();
		if !aside.read_only {
			if aside.status == AsideStatus::Live {
				add("btw-stop", Some("stop"), stencil_i18n::tr!("view_dock.stop"), AsideAction::Stop);
			} else {
				if !aside.active {
					add(
						"btw-reply",
						Some("corner-down-right"),
						stencil_i18n::tr!("view_btw.follow_up"),
						AsideAction::Talk,
					);
				}
				if answered && !aside.latest().sent {
					add(
						"btw-steer",
						Some("send"),
						stencil_i18n::tr!("view_btw.steer"),
						AsideAction::Steer,
					);
				}
			}
		}
		if answered {
			add(
				"btw-copy",
				Some("copy"),
				stencil_i18n::tr!("view_transcript.copy_reply"),
				AsideAction::Copy,
			);
			if aside.turns.len() > 1 {
				add(
					"btw-copy-conversation",
					None,
					stencil_i18n::tr!("view_btw.copy_conversation"),
					AsideAction::CopyAll,
				);
			}
		}
		if aside.folded {
			add("btw-expand", None, stencil_i18n::tr!("view_btw.show"), AsideAction::Fold(false));
		} else {
			add("btw-fold", Some("chev"), stencil_i18n::tr!("view_btw.fold"), AsideAction::Fold(true));
		}
		tools
	}

	/// The menus offering `tools`.
	fn menus(tools: &[Self]) -> Actions {
		tools.iter().fold(Actions::new(), |actions, tool| {
			let mut item = MenuItem::new(tool.act, tool.label.as_str());
			if let Some(icon) = tool.icon {
				item = item.icon(icon);
			}
			actions.menu(item.clone()).hold(item)
		})
	}

	/// Its icon in the note `entry`'s corner.
	fn node(&self, entry: u64) -> Option<Node<Msg>> {
		Some(
			ui::icon(self.icon?)
				.key(self.act)
				.role("omp.btw.note.tool")
				.title(self.label.as_str())
				.aria(self.label.as_str())
				.actions(Actions::new().click(self.act))
				.on_click(Msg::Transcript(Action::Aside(entry, self.action)))
				.into(),
		)
	}
}

/// The note of `aside`, entry `entry`, keyed `key`.
pub fn node(aside: &Aside, entry: u64, key: &str) -> Node<Msg> {
	let tools = Tool::all(aside);
	let menus = Tool::menus(&tools);
	let live = aside.status == AsideStatus::Live;
	let question = aside.turns[0].question.trim();
	let tag = || Span::new("btw").style("accent");
	if aside.folded {
		let open = Msg::Transcript(Action::Aside(entry, AsideAction::Fold(false)));
		let row = ui::row()
			.key(key)
			.role("omp.btw.note.folded")
			.gap("sm")
			.align("center")
			.title(stencil_i18n::tr!("view_btw.show").into_owned())
			.actions(menus.click("btw-expand"))
			.on_click(open)
			.child(ui::icon("chev-r").key("chev"))
			.child(
				ui::text([
					tag(),
					Span::new("  "),
					Span::new(question.lines().next().unwrap_or_default()),
				])
				.key("topic")
				.role("omp.btw.note.topic")
				.truncate("end")
				.lines(1u32),
			)
			.children(live.then(|| ui::spinner().key("spin")));
		return tools
			.iter()
			.fold(row, |row, tool| {
				row.on_action(tool.act, Msg::Transcript(Action::Aside(entry, tool.action)))
			})
			.into();
	}
	let mut note = ui::col()
		.key(key)
		.role("omp.btw.note")
		.gap("sm")
		.actions(menus)
		.child(
			ui::row()
				.key("head")
				.role("omp.btw.note.head")
				.gap("sm")
				.align("start")
				.wrap(true)
				.child(ui::text(tag()).key("tag").role("omp.btw.note.tag"))
				.child(
					ui::md(question)
						.key("question")
						.role("omp.btw.note.question"),
				)
				.child(
					ui::row()
						.key("tools")
						.role("omp.btw.note.actions")
						.gap("xs")
						.align("center")
						.children(tools.iter().filter_map(|tool| tool.node(entry))),
				),
		);
	for tool in &tools {
		note = note.on_action(tool.act, Msg::Transcript(Action::Aside(entry, tool.action)));
	}
	let latest = aside.turns.len() - 1;
	note = note.children(aside.turns.iter().enumerate().map(|(i, turn)| {
		let current = i == latest;
		let can_pass = current && !aside.read_only && !live && !turn.sent;
		self::turn(turn, i, live && current, can_pass, entry, key)
	}));
	let status = |spans: Vec<Span>| {
		ui::text(spans)
			.key("status")
			.role("omp.btw.note.status")
			.wrap("word")
	};
	match &aside.status {
		AsideStatus::Live => {
			if aside.call.is_none()
				&& aside.latest().answer.is_empty()
				&& !aside.latest().thought.is_empty()
			{
				return note.into();
			}
			let doing = aside.call.as_ref().map_or_else(
				|| stencil_i18n::tr!("view_transcript.thinking"),
				|(_, title)| title.as_str().into(),
			);
			note = note.child(status(vec![
				Span::new("●").style("accent").fx("pulse"),
				Span::new(format!(" {doing}")).style("accent"),
			]));
		},
		AsideStatus::Done if aside.latest().answer.trim().is_empty() => {
			let none = stencil_i18n::tr!("view_tools_generic.no_output").into_owned();
			note = note.child(status(vec![Span::new(none).style("muted")]));
		},
		AsideStatus::Done if aside.latest().sent => {
			let sent = stencil_i18n::tr!("view_btw.sent").into_owned();
			note = note.child(status(vec![Span::new(sent).style("success")]));
		},
		AsideStatus::Done => {},
		AsideStatus::Stopped => {
			let stopped = stencil_i18n::tr!("view_transcript.interrupted").into_owned();
			note = note.child(status(vec![Span::new(stopped).style("muted")]));
		},
		AsideStatus::Failed(why) => {
			note = note.child(
				ui::text(Span::new(why.as_str()).style("error"))
					.key("error")
					.role("omp.btw.error")
					.wrap("word"),
			);
		},
	}
	note.into()
}

/// One turn: a follow-up question, the agent's thought and its answer.
fn turn(
	turn: &SideTurn,
	i: usize,
	live: bool,
	can_pass: bool,
	entry: u64,
	card: &str,
) -> Node<Msg> {
	let key = format!("turn-{i}");
	let mut col = ui::col()
		.key(key.as_str())
		.role("omp.btw.note.turn")
		.gap("sm");
	if i > 0 {
		col = col.child(
			ui::md(turn.question.as_str())
				.key("question")
				.role("omp.btw.followup"),
		);
	}
	let answer = turn.answer.trim();
	let thought = turn.thought.trim();
	if !thought.is_empty() {
		let thinking = live && answer.is_empty();
		let (role, label) = if thinking {
			("omp.thinking.live", stencil_i18n::tr!("view_transcript.thinking"))
		} else {
			("omp.thinking", stencil_i18n::tr!("view_transcript.thought"))
		};
		col = col.child(
			ui::section()
				.key("thinking")
				.role(role)
				.collapsible(true)
				.collapsed(!thinking)
				.head(format!("main.{card}.{key}.thinking.head"))
				.child(ui::text(Span::new(label.into_owned()).style("muted")).key("head"))
				.child(ui::md(thought).key("body").stream(thinking)),
		);
	}
	let [before, pass] = offer(answer, &turn.question).unwrap_or([answer, ""]);
	col = col.children((!before.is_empty()).then(|| ui::md(before).key("answer").stream(live)));
	if !pass.is_empty() {
		let mut offered = ui::col()
			.key("offer")
			.role("omp.btw.inject")
			.gap("xs")
			.child(ui::md(pass).key("text"));
		if can_pass {
			let send = stencil_i18n::tr!("view_btw.send_as_steer").into_owned();
			offered = offered.child(
				ui::text(Span::new(send).style("accent"))
					.key("send")
					.role("omp.btw.inject.action")
					.actions(Actions::new().click("btw-pass"))
					.on_click(Msg::Transcript(Action::Aside(entry, AsideAction::Pass))),
			);
		}
		col = col.child(offered);
	}
	col.into()
}
