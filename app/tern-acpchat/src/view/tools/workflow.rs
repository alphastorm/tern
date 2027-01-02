//! Antigravity's workflow log and its final result. Treat both as text:
//! the workflow's script is run by Antigravity, never by the view.

use tern_sdk::ui::{self, AgentStatus, Node, Span};

use super::{Card, Clamp, Cx, error_message, fail, input, output_text, stats_text};
use crate::{
	model::{Tool, ToolStatus},
	msg::Msg,
};

const PREVIEW_ENTRIES: usize = 60;

enum Entry<'a> {
	Phase(&'a str),
	Agent { kind: &'a str, name: &'a str, status: AgentStatus, answer: &'a str },
	Note(&'a str),
}

fn agent(line: &str) -> Option<Entry<'_>> {
	let (kind, rest) = line.strip_prefix("[agent:")?.split_once("] ")?;
	for (at, _) in rest.match_indices(": ") {
		let state = &rest[at + 2..];
		let end = state.find([' ', ':', '\n']).unwrap_or(state.len());
		let status = match &state[..end] {
			"pending" | "queued" => AgentStatus::Pending,
			"running" => AgentStatus::Running,
			"done" => AgentStatus::Done,
			"error" | "failed" => AgentStatus::Failed,
			"canceled" | "cancelled" => AgentStatus::Aborted,
			_ => continue,
		};
		let suffix = &state[end..];
		// Antigravity puts the conversation id in parentheses before the
		// answer, not in it.
		let suffix = if let Some(after) = suffix.strip_prefix(" (") {
			let Some((_, tail)) = after.split_once(')').filter(|(id, _)| crate::agy::uuid(id)) else {
				continue;
			};
			tail
		} else {
			suffix
		};
		let Some(answer) = suffix
			.strip_prefix(": ")
			.or_else(|| suffix.is_empty().then_some(""))
		else {
			continue;
		};
		return Some(Entry::Agent { kind, name: &rest[..at], status, answer });
	}
	None
}

/// The result's header, entries, and what the script printed. A live snapshot
/// starts at the entries without the result header.
fn sections(text: &str) -> (&str, &str, &str) {
	let (text, output) = if let Some(output) = text.strip_prefix("Output:\n") {
		("", output)
	} else {
		text.split_once("\nOutput:\n").unwrap_or((text, ""))
	};
	let (header, log) = if text.starts_with("- ") {
		("", text)
	} else if let Some(log) = text.strip_prefix("Logs:\n") {
		("", log)
	} else if let Some(parts) = text.split_once("\nLogs:\n") {
		parts
	} else if let Some(start) = text.find("\n- ") {
		(&text[..start], &text[start + 1..])
	} else {
		(text, "")
	};
	(header.trim(), log, output.trim_end())
}

fn entries(log: &str) -> impl Iterator<Item = Entry<'_>> {
	log.strip_prefix("- ")
		.or_else(|| log.split_once("\n- ").map(|(_, rest)| rest))
		.into_iter()
		.flat_map(|text| text.split("\n- "))
		.map(|text| {
			let text = text.trim_end();
			if let Some(phase) = text.strip_prefix("[phase] ") {
				Entry::Phase(phase.trim())
			} else {
				agent(text).unwrap_or(Entry::Note(text))
			}
		})
}

/// The latest phase and the number of agents that have stopped working.
pub(in crate::view) fn progress(text: &str) -> Option<String> {
	let (_, log, _) = sections(text);
	let (mut phase, mut done, mut count) = ("", 0, 0);
	for entry in entries(log) {
		match entry {
			Entry::Phase(name) => phase = name,
			Entry::Agent { status, .. } => {
				count += 1;
				done += usize::from(!matches!(status, AgentStatus::Running | AgentStatus::Pending));
			},
			Entry::Note(_) => {},
		}
	}
	match (phase, count) {
		("", 0) => None,
		(phase, 0) => Some(phase.to_owned()),
		(phase, _) => {
			let agents = stencil_i18n::tr!("view_tools_workflow.progress", done = done, count = count);
			Some(if phase.is_empty() {
				agents
			} else {
				format!("{phase} · {agents}")
			})
		},
	}
}

pub(super) fn card(tool: &Tool, cx: &Cx<'_>) -> Card {
	let mut card = Card::new(stencil_i18n::tr!("view_tools_workflow.title"), "text");
	card.target = input(tool, "Description").map(|text| text.trim().to_owned());
	let live = tool.streamed_output();
	let result = if tool.status.settled() || live.is_none() {
		output_text(tool)
	} else {
		None
	};
	let (header, mut log, mut output) = result.as_deref().map_or(("", "", ""), sections);
	if log.is_empty()
		&& let Some(live) = live
	{
		let (_, snapshot, printed) = sections(live);
		log = snapshot;
		if output.is_empty() {
			output = printed;
		}
	}
	if tool.status == ToolStatus::Error {
		let message = header
			.strip_prefix("Duration: ")
			.map_or(header, |rest| rest.split_once('\n').map_or("", |(_, message)| message));
		let missing;
		let message = if message.is_empty() {
			missing = error_message(tool).unwrap_or_else(|| {
				stencil_i18n::tr!("view_tools_mod.tool_failed", tool = card.title.as_str())
			});
			&missing
		} else {
			message
		};
		fail(&mut card, message);
	}
	let entries: Vec<_> = entries(log).collect();
	let count = entries
		.iter()
		.filter(|entry| matches!(entry, Entry::Agent { .. }))
		.count();
	if count > 0 {
		card
			.meta
			.push(stencil_i18n::tr!("counts.agents", count = count).into());
	}
	let open = cx.fold(&tool.id) == Some(false);
	let hidden = if open {
		0
	} else {
		entries.len().saturating_sub(PREVIEW_ENTRIES)
	};
	if hidden > 0 {
		card.body.extend(
			stats_text(&[&stencil_i18n::tr!("counts.more_lines", count = hidden)])
				.map(|note| note.key("earlier")),
		);
	}
	for (i, entry) in entries.into_iter().enumerate().skip(hidden) {
		card.body.push(row(i, entry));
	}
	if !output.is_empty() {
		card.body.push(ui::code(output).key("output").into());
	}
	if let Some(path) = input(tool, "ScriptPath").filter(|s| !s.trim().is_empty()) {
		if card.body.is_empty() {
			card.preview = Some(Clamp::None);
		}
		card.body.push(
			ui::text(path)
				.key("script")
				.wrap("word")
				.hidden(!open)
				.into(),
		);
	} else if open && let Some(script) = input(tool, "Script").filter(|s| !s.trim().is_empty()) {
		card.body.push(
			ui::code(script.trim_end())
				.key("script")
				.lang("python")
				.into(),
		);
	}
	card
}

fn row(i: usize, entry: Entry<'_>) -> Node<Msg> {
	let key = format!("entry:{i}");
	let (text, style) = match entry {
		Entry::Phase(phase) => (phase, "strong"),
		Entry::Note(note) => (note, "muted"),
		Entry::Agent { kind, name, status, answer } => {
			let mut row = ui::agent(name)
				.key(key)
				.role("omp.tool.workflow.agent")
				.status(status);
			if kind != "self" {
				row = row.agent(kind);
			}
			if !answer.is_empty() {
				let decoded = serde_json::from_str::<String>(answer);
				row = row.task(decoded.as_deref().unwrap_or(answer));
			}
			return row.into();
		},
	};
	ui::text(Span::new(text).style(style))
		.key(key)
		.wrap("word")
		.into()
}

#[cfg(test)]
mod tests {
	use serde_json::json;

	use super::super::testkit::{all, apply, end, live, render, tool};

	#[test]
	#[cfg(any(target_os = "macos", target_os = "linux", windows))]
	fn a_failed_live_workflow_keeps_its_last_progress_alongside_the_error() {
		let mut t = live();
		apply(&mut t, &[json!({"sessionUpdate": "tool_call", "toolCallId": "flow",
			"name": "run_workflow", "title": "Run run_workflow", "status": "in_progress",
			"rawInput": {"Description": "Ask", "Script": "print(4)"}})]);
		t.printed("flow", "- [phase] Warm up\n- [agent:self] Sum: running".into());
		apply(&mut t, &[json!({"sessionUpdate": "tool_call_update", "toolCallId": "flow",
			"status": "failed", "rawOutput": "workflow execution failed\nTraceback:\nValueError: bad input"})]);
		let nodes = render(&t);
		assert_eq!(all(tool(&nodes, "flow"), "agent")[0].props()["status"], "running");
		assert!(
			t.printed("flow", "- [phase] Warm up\n- [agent:self] Sum: error: no such model".into())
		);
		let nodes = render(&t);
		let card = tool(&nodes, "flow");
		assert_eq!(all(card, "agent")[0].props()["task"], "no such model");
		let lines: Vec<_> = all(card, "text")
			.into_iter()
			.filter_map(|line| line.props().get("spans")?[0]["t"].as_str())
			.collect();
		assert_eq!(lines, [
			"workflow execution failed\nTraceback:\nValueError: bad input",
			"Warm up"
		]);
	}

	#[test]
	fn another_tools_run_workflow_keeps_its_plain_text_result() {
		let mut t = live();
		apply(&mut t, &[
			json!({"sessionUpdate": "tool_call", "toolCallId": "named", "name": "run_workflow",
				"title": "Run a recipe", "kind": "other", "status": "completed",
				"rawInput": {"workflow": "package"}, "rawOutput": "The package is ready"}),
			json!({"sessionUpdate": "tool_call", "toolCallId": "title", "title": "Run run_workflow",
				"kind": "other", "status": "completed", "rawInput": {"Description": "Package"},
				"rawOutput": "Artifact published"}),
		]);
		let nodes = render(&t);
		for (id, expected) in [("named", "The package is ready"), ("title", "Artifact published")] {
			let output = all(tool(&nodes, id), "ansi");
			assert_eq!(output.len(), 1, "a generic tool prints its result");
			assert_eq!(output[0].props()["text"], expected);
		}
	}

	#[test]
	fn unfolding_a_file_workflow_shows_its_path_even_without_output() {
		let mut t = live();
		let path = "/nonexistent/workflows/check plan.py";
		apply(&mut t, &[json!({"sessionUpdate": "tool_call", "toolCallId": "flow",
			"title": "Run run_workflow", "kind": "other", "status": "completed",
			"rawInput": {"Description": "Check", "ScriptPath": path}})]);
		let nodes = render(&t);
		assert_eq!(tool(&nodes, "flow").props()["collapsible"], true);
		t.toggle("flow", false);
		let nodes = render(&t);
		let card = tool(&nodes, "flow");
		assert!(
			all(card, "text")
				.iter()
				.any(|row| row.props().get("text").and_then(|v| v.as_str()) == Some(path)
					&& row.props().get("hidden").and_then(|v| v.as_bool()) != Some(true))
		);
		assert!(all(card, "code").is_empty(), "a filename is not script contents");
	}

	#[test]
	fn status_words_inside_a_workflow_role_do_not_change_its_identity() {
		let mut t = live();
		apply(&mut t, &[json!({"sessionUpdate": "tool_call", "toolCallId": "flow",
			"name": "run_workflow", "title": "Run run_workflow", "status": "completed",
			"rawInput": {"Description": "Check", "Script": "print(4)"},
			"rawOutput": "Logs:\n- [agent:self] QA: running checks: done\
			 \x20(3c55051a-1bb2-44d7-8118-9844246e99a8): \"green\""
		})]);
		let nodes = render(&t);
		let agent = all(tool(&nodes, "flow"), "agent")[0].props();
		assert_eq!(agent["name"], "QA: running checks");
		assert_eq!(agent["status"], "done");
		assert_eq!(agent["task"], "green");
	}

	#[test]
	fn a_workflow_card_shows_phases_answers_notes_and_output() {
		let call = |id: &str, status: &str, text: &str| {
			json!({"sessionUpdate": "tool_call", "toolCallId": id, "name": "run_workflow",
				"title": "Run run_workflow", "kind": "other", "status": status,
				"rawInput": {"Description": "Ask two questions", "Script": "print(4)\n"},
				"content": [{"type": "content", "content": {"type": "text", "text": text}}]})
		};
		let mut transcript = live();
		apply(&mut transcript, &[
			call(
				"flow",
				"completed",
				"Duration: 2s\nWorkflow \"Ask two questions\" completed.\nLogs:\n- [phase] Warm up\n- \
				 Asking\n  two agents\n- [agent:self] Capital: France: done \
				 (3c55051a-1bb2-44d7-8118-9844246e99a8): \"Paris\\nis it\"\n- [agent:critic] Sum: \
				 error: no such agent\nOutput:\n4\n",
			),
			call("failed", "failed", "workflow execution failed: ValueError"),
		]);
		end(&mut transcript);
		let nodes = render(&transcript);
		let card = tool(&nodes, "flow");
		assert_eq!(card.props()["title"], "Workflow");
		assert_eq!(card.props()["target"], "Ask two questions");
		assert_eq!(card.props()["meta"], json!(["2 agents"]));
		let agents = all(card, "agent");
		assert_eq!(agents.len(), 2);
		assert_eq!(agents[0].props()["name"], "Capital: France");
		assert_eq!(agents[0].props()["task"], "Paris\nis it");
		assert_eq!(agents[1].props()["status"], "failed");
		assert_eq!(agents[1].props()["task"], "no such agent");
		let lines: Vec<_> = all(card, "text")
			.into_iter()
			.filter_map(|line| line.props().get("spans")?[0]["t"].as_str())
			.collect();
		assert_eq!(lines, ["Warm up", "Asking\n  two agents"]);
		let code = all(card, "code");
		assert_eq!(code.len(), 1, "the preview shows output, not Python");
		assert_eq!(code[0].props()["text"], "4");
		assert_eq!(tool(&nodes, "failed").props()["tone"], "error");

		transcript.toggle("flow", false);
		let nodes = render(&transcript);
		let code = all(tool(&nodes, "flow"), "code");
		assert!(
			code
				.iter()
				.any(|code| code.props().get("lang") == Some(&json!("python"))
					&& code.props()["text"] == "print(4)")
		);
	}
}
