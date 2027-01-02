//! Side questions (`/btw`).

use super::{super::btw::Step, *};
use crate::{
	model::{Aside, AsideStatus},
	view::{Context, Main},
};

/// `initialize`'s answer from an Antigravity that forks sessions.
fn init() -> Value {
	json!({
		"protocolVersion": 1,
		"agentInfo": {"name": "Antigravity ACP Server", "version": "1.6.4"},
		"agentCapabilities": {"loadSession": true,
			"sessionCapabilities": {"fork": {}, "close": {}, "list": {}}},
	})
}

/// Select options at these values.
fn config(values: &[(&str, &str)]) -> Value {
	values
		.iter()
		.map(|(id, value)| {
			json!({"id": id, "name": id, "type": "select", "currentValue": value,
				"options": [{"value": value, "name": value}]})
		})
		.collect()
}

impl Chat {
	/// The side questions' notes.
	fn asides(&self) -> Vec<&Aside> {
		self
			.app
			.transcript
			.items()
			.iter()
			.filter_map(|item| match &item.entry {
				Entry::Aside(aside) => Some(&**aside),
				_ => None,
			})
			.collect()
	}

	/// The agent answers the one side question's request in flight at `step`.
	fn aside_reply(&mut self, step: Step, result: Result<Value, RpcError>) {
		self.reply(|p| matches!(p, Pending::Aside { step: s, .. } if *s == step), result);
	}

	/// Asks `/btw question` and has the agent fork the session as `fork`.
	fn ask_aside(&mut self, question: &str, fork: &str) {
		self.submit(&format!("/btw {question}"), Delivery::Interrupt);
		self.aside_reply(Step::Fork, Ok(json!({"sessionId": fork})));
	}

	/// The notices on screen.
	fn notices(&self) -> Vec<&str> {
		self
			.app
			.transcript
			.items()
			.iter()
			.filter_map(|item| match &item.entry {
				Entry::Notice { text, .. } => Some(text.as_str()),
				_ => None,
			})
			.collect()
	}

	/// Asks a question and has its fork answer and close.
	fn answered_aside(&mut self, question: &str, fork: &str, answer: &str) {
		self.ask_aside(question, fork);
		self.stream_in(fork, answer);
		self.aside_reply(Step::Ask, Ok(json!({"stopReason": "end_turn"})));
	}

	fn side_key(&self) -> u64 {
		self.app.transcript.asides().next().expect("a card").0
	}

	/// Acts on a tool visible at the side card's head.
	fn side_tool(&mut self, action: &str) {
		let id = self.side_key();
		self.act(&format!("main.e{id}.head.tools.{action}"), action, Value::Null);
	}

	fn press(&mut self, key: &str) {
		self
			.app
			.input(&mut self.ui, tern_sdk::Input::Key(chord(key)));
	}

	fn pass_offer(&mut self) {
		let note = self.side_key();
		self.act(&format!("main.e{note}.turn-0.offer.send"), "btw-pass", Value::Null);
	}

	fn attach_image(&mut self, bytes: Vec<u8>) {
		self
			.app
			.draft
			.composer
			.attach(crate::composer::Attachment::new(bytes, "image/png".to_owned()));
	}

	fn load_side_session(&mut self, id: &str) {
		self.app.reopen(acp::SessionId::new(id.to_owned()));
		self.reply(|p| matches!(p, Pending::Load(_)), Ok(json!({})));
	}
}

#[test]
fn a_side_question_is_answered_in_its_note_while_the_turn_goes_on() {
	let mut chat = Chat::with(init());
	chat.submit("work", Delivery::Interrupt);
	chat.stream("working");
	chat.ask_aside("why?", "fork");

	let sent = chat.wire(3);
	assert_eq!(sent[1]["method"], "session/fork");
	assert_eq!(sent[1]["params"]["sessionId"], "s1");
	assert_eq!(sent[2]["method"], "session/prompt");
	assert_eq!(sent[2]["params"]["sessionId"], "fork");
	let prompt = sent[2]["params"]["prompt"].as_array().expect("blocks");
	assert_eq!(prompt.last().expect("the question")["text"], "why?");

	chat.stream_in("fork", "Let me look.");
	chat.update_in(
		"fork",
		json!({"sessionUpdate": "tool_call", "toolCallId": "c1", "title": "Read a.rs",
			"kind": "read", "status": "in_progress"}),
	);
	assert_eq!(chat.asides()[0].call.as_ref().expect("a call").1, "Read a.rs");
	chat.update_in(
		"fork",
		json!({"sessionUpdate": "tool_call_update", "toolCallId": "c1", "status": "completed"}),
	);
	assert_eq!(chat.asides()[0].call, None);
	chat.stream_in("fork", "Because.");
	chat.update_in("fork", json!({"sessionUpdate": "session_info_update", "title": "Side"}));
	chat.stream(" still");

	// The answer ends the note alone: the turn runs on, and nothing of it
	// reached the chat.
	chat.aside_reply(Step::Ask, Ok(json!({"stopReason": "end_turn"})));
	let aside = chat.asides()[0];
	assert_eq!(aside.latest().answer, "Let me look.\n\nBecause.");
	assert_eq!(aside.status, AsideStatus::Done);
	assert_eq!(chat.running(), Some(false));
	assert!(chat.says("working still"));
	assert!(!chat.says("Because."));
	assert_eq!(chat.cards(), 1);
	assert_eq!(chat.app.transcript.session.title, None);
	let sent = chat.wire(4);
	assert_eq!(sent[3]["method"], "session/close");
	assert_eq!(sent[3]["params"]["sessionId"], "fork");
	assert!(sent.iter().all(|m| m["method"] != "session/cancel"));

	// What the closed fork still sends goes nowhere.
	chat.stream_in("fork", "late");
	assert_eq!(chat.asides()[0].latest().answer, "Let me look.\n\nBecause.");
	assert!(!chat.says("late"));
}

#[test]
fn a_side_question_the_agent_cant_take_says_so_and_stays_out_of_the_chat() {
	// An Antigravity from before it forked sessions.
	let mut chat = Chat::agy();
	chat.submit("/btw why?", Delivery::Interrupt);
	assert!(chat.asides().is_empty());
	assert!(chat.notices()[0].contains("/btw"), "{:?}", chat.notices());
	assert_eq!(chat.running(), None);
	chat.submit("next", Delivery::Interrupt);
	assert_eq!(chat.prompted(1), ["next"], "only the next prompt went out");

	// It forks, but not this session.
	let mut chat = Chat::with(init());
	chat.submit("/btw why?", Delivery::Interrupt);
	let refusal = RpcError::new(-32603, "forking is not supported");
	chat.aside_reply(Step::Fork, Err(refusal));
	let AsideStatus::Failed(why) = &chat.asides()[0].status else {
		panic!("the note failed");
	};
	assert!(why.contains("/btw") && why.contains("forking is not supported"), "{why}");
	assert_eq!(chat.running(), None);

	// Without a question there is nothing to fork for.
	chat.submit("/btw", Delivery::Interrupt);
	assert_eq!(chat.asides().len(), 1);
	chat.press("escape");
	chat.submit("next", Delivery::Interrupt);
	assert_eq!(chat.sent(2), ["session/fork", "session/prompt"]);
}

#[test]
fn another_agents_btw_goes_to_the_agent() {
	let mut chat = Chat::with(json!({
		"protocolVersion": 1,
		"agentInfo": {"name": "claude-agent-acp", "version": "1.0.0"},
		"agentCapabilities": {"sessionCapabilities": {"fork": {}}},
	}));
	chat.app.launch.agent.id = "claude".to_owned();
	chat.app.transcript.session.commands = vec![acp::AvailableCommand::new("btw", "Theirs")];
	let listed = |chat: &Chat| {
		let commands = chat.app.all_commands();
		let btw = commands.into_iter().filter(|c| c.name == "btw");
		btw.map(|c| c.about).collect::<Vec<_>>()
	};
	assert_eq!(listed(&chat), ["Theirs"]);
	chat.submit("/btw why?", Delivery::Interrupt);
	assert_eq!(chat.prompted(1), ["/btw why?"]);
}

#[test]
fn the_fork_gets_the_sessions_settings_before_the_question() {
	let mut chat = Chat::with(init());
	let open = [("model", "orchestrator"), ("orchestrator_planner", "neon"), ("mode", "plan")];
	chat.app.transcript.session.config = serde_json::from_value(config(&open)).expect("options");
	chat.submit("/btw why?", Delivery::Interrupt);
	// The planner shows only once the model is the orchestrator.
	let fork = json!({"sessionId": "fork",
		"configOptions": config(&[("model", "neon"), ("mode", "plan")])});
	chat.aside_reply(Step::Fork, Ok(fork));
	let set = &chat.wire(2)[1]["params"];
	assert_eq!((&set["sessionId"], &set["configId"]), (&json!("fork"), &json!("model")));
	assert_eq!(set["value"], "orchestrator");
	let set =
		config(&[("model", "orchestrator"), ("orchestrator_planner", "carbon"), ("mode", "plan")]);
	chat.aside_reply(Step::Configure, Ok(json!({"configOptions": set})));
	assert_eq!(chat.wire(3)[2]["params"]["configId"], "orchestrator_planner");
	// A value that doesn't take is set once, not forever.
	chat.aside_reply(Step::Configure, Ok(json!({"configOptions": set})));
	assert_eq!(chat.wire(4)[3]["method"], "session/prompt");
}

#[test]
fn stopping_a_side_question_leaves_the_turn_alone() {
	let mut chat = Chat::with(init());
	chat.submit("work", Delivery::Interrupt);
	chat.ask_aside("why?", "fork");
	chat.stream_in("fork", "Because");
	let id = chat.app.transcript.items().last().expect("the note").id;
	chat.act(&format!("main.e{id}.head.tools.btw-stop"), "btw-stop", Value::Null);
	assert_eq!(chat.asides()[0].status, AsideStatus::Stopped);
	assert_eq!(chat.asides()[0].latest().answer, "Because");
	assert_eq!(chat.running(), Some(false));
	let sent = chat.wire(5);
	let stops: Vec<_> = sent[3..]
		.iter()
		.map(|m| (m["method"].as_str(), m["params"]["sessionId"].as_str()))
		.collect();
	assert_eq!(stops, [
		(Some("session/cancel"), Some("fork")),
		(Some("session/close"), Some("fork"))
	]);
	chat.aside_reply(Step::Ask, Ok(json!({"stopReason": "cancelled"})));

	// Stopped before the fork was made: it closes unasked.
	chat.submit("/btw and?", Delivery::Interrupt);
	assert!(chat.app.stop_asides());
	chat.aside_reply(Step::Fork, Ok(json!({"sessionId": "fork2"})));
	let sent = chat.wire(7);
	assert_eq!(sent[6]["method"], "session/close");
	assert_eq!(sent[6]["params"]["sessionId"], "fork2");
	assert_eq!(chat.running(), Some(false));
}

#[test]
fn what_a_side_question_asks_the_user_is_declined_without_a_sheet() {
	let mut chat = Chat::with(init());
	chat.ask_aside("why?", "fork");
	let request = |session: &str| {
		serde_json::from_value(json!({"sessionId": session,
			"toolCall": {"toolCallId": "c1", "title": "rm", "kind": "execute", "status": "pending"},
			"options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"},
				{"optionId": "deny", "name": "Deny", "kind": "reject_once"}]}))
		.expect("a permission request")
	};
	let ask = Event::Permission { id: json!(7), request: request("fork") };
	chat.app.event(&mut chat.ui, ask);
	chat.app.show_waiting();
	assert!(chat.app.requests.blocker().is_none());
	let answer = &chat.wire(3)[2];
	assert_eq!(answer["id"], 7);
	assert_eq!(answer["result"]["outcome"]["optionId"], "deny");

	// The chat's own still ask.
	let ask = Event::Permission { id: json!(8), request: request("s1") };
	chat.app.event(&mut chat.ui, ask);
	chat.app.show_waiting();
	assert!(chat.app.requests.blocker().is_some());
}

#[test]
fn leaving_the_session_stops_its_side_questions() {
	let mut chat = Chat::with(init());
	chat.ask_aside("why?", "fork");
	chat.app.new_session();
	chat.reply(|p| matches!(p, Pending::New(..)), Ok(json!({"sessionId": "s2"})));
	assert!(!chat.app.stop_asides(), "none runs any more");
	chat.wire_until(|sent| {
		let closed = |id: &str| {
			sent
				.iter()
				.any(|m| m["method"] == "session/close" && m["params"]["sessionId"] == id)
		};
		closed("fork") && closed("s1")
	});

	// The agent exits: the note doesn't wait for an answer.
	chat.ask_aside("again?", "fork2");
	let closed = Event::Closed { status: None, stderr: Vec::new() };
	chat.app.event(&mut chat.ui, closed);
	assert_eq!(chat.asides()[0].status, AsideStatus::Stopped);
}

#[test]
fn side_questions_sessions_are_neither_listed_nor_continued() {
	let mut chat = Chat::with(init());
	chat.ask_aside("why?", "fork");
	chat.app.session.id = None;
	let request = Request {
		what:   Pending::Newest,
		method: acp::AGENT_METHOD_NAMES.session_list,
		params: Value::Null,
	};
	let sessions = json!({"sessions": [
		{"sessionId": "s1", "cwd": "/w", "updatedAt": "2026-12-01T00:00:00Z"},
		{"sessionId": "fork", "cwd": "/w", "updatedAt": "2026-12-02T00:00:00Z"},
	]});
	chat.app.answer(&mut chat.ui, request, Ok(sessions));
	assert_eq!(chat.app.session.opening, Some(acp::SessionId::new("s1")));
}

#[test]
fn a_page_of_side_questions_alone_is_followed_to_the_chats_behind_it() {
	let mut chat = Chat::with(init());
	chat.ask_aside("why?", "fork");
	chat.app.session.id = None;
	chat.app.list(None, Pending::Newest);
	let forks = json!({"sessions": [{"sessionId": "fork", "cwd": "/w"}], "nextCursor": "p2"});
	chat.reply(|p| matches!(p, Pending::Newest), Ok(forks));
	assert_eq!(chat.app.session.opening, None);
	let chats = json!({"sessions": [{"sessionId": "s1", "cwd": "/w"}]});
	chat.reply(|p| matches!(p, Pending::Newest), Ok(chats));
	assert_eq!(chat.app.session.opening, Some(acp::SessionId::new("s1")));
}

/// The blocks of the prompt to `session`.
fn prompt_blocks<'a>(wire: &'a [Value], session: &str) -> &'a [Value] {
	let prompt = wire
		.iter()
		.find(|m| m["method"] == "session/prompt" && m["params"]["sessionId"] == session)
		.expect("a prompt for the session");
	prompt["params"]["prompt"]
		.as_array()
		.expect("prompt blocks")
}

fn prompt_texts(wire: &[Value], session: &str) -> Vec<String> {
	prompt_blocks(wire, session)
		.iter()
		.filter_map(|b| b["text"].as_str().map(str::to_owned))
		.collect()
}

#[test]
fn a_follow_up_goes_to_the_side_conversation_until_esc() {
	let mut chat = Chat::with(init());
	chat.answered_aside("Which file?", "fork1", "notes.md");
	chat.side_tool("btw-reply");
	chat.app.draft.composer.set("Who wrote it?", None);
	chat.press("enter");
	assert!(chat.app.draft.composer.text.is_empty(), "the draft went out");
	chat.aside_reply(Step::Fork, Ok(json!({"sessionId": "fork2"})));
	let texts = prompt_texts(&chat.wire(5), "fork2");
	assert!(
		texts[0].contains("Q: Which file?\n\nA: notes.md"),
		"the fork didn't receive the earlier side turn: {texts:?}"
	);
	assert_eq!(texts.last().map(String::as_str), Some("Who wrote it?"));

	chat.app.draft.composer.set("Is there a source?", None);
	chat.press("enter");
	assert_eq!(chat.app.draft.composer.text, "Is there a source?", "still answering");
	chat.stream_in("fork1", "Late text from the first fork.");
	chat.stream_in("fork2", "Nobody says.");
	chat.aside_reply(Step::Ask, Ok(json!({"stopReason": "end_turn"})));
	let asides = chat.asides();
	assert_eq!(asides.len(), 1, "one card");
	assert_eq!(
		asides[0].text(),
		"Q: Which file?\n\nA: notes.md\n\nQ: Who wrote it?\n\nA: Nobody says."
	);

	let note = chat.side_key();
	chat.side_tool("btw-fold");
	assert!(chat.asides()[0].folded);
	assert_eq!(chat.app.draft.side, None);
	chat.act(&format!("main.e{note}"), "btw-expand", Value::Null);
	assert!(!chat.asides()[0].folded);
	assert_eq!(chat.app.draft.side, None, "reading doesn't switch the composer");

	chat.answered_aside("Which branch?", "fork3", "main");
	chat.submit("/btw", Delivery::Interrupt);
	assert!(chat.asides()[1].active, "only the most recent card is selected");
	assert!(!chat.asides()[0].active);
	let selected = chat.app.draft.side.expect("the note");
	chat.act("dock.composer.editor.line.mode", "back", Value::Null);
	assert_eq!(chat.app.draft.side, None);
	chat.submit("/btw", Delivery::Interrupt);
	assert_eq!(chat.app.draft.side, Some(selected));
	chat.press("escape");
	assert_eq!(chat.app.draft.side, None);
	assert!(!chat.asides()[1].active);
	chat.app.draft.composer.set("Go on.", None);
	chat.press("enter");
	assert_eq!(prompt_texts(&chat.wire(10), "s1"), ["Go on."]);
}

#[test]
fn the_main_chat_is_told_of_a_side_conversation_or_of_what_its_answer_offers() {
	let mut chat = Chat::with(init());
	chat.answered_aside("Is it slow?", "fork", "Yes, by 3 ms.");
	chat.app.draft.composer.set("An unsent draft", None);
	chat.side_tool("btw-steer");
	assert!(chat.asides()[0].latest().sent);
	assert_eq!(chat.app.draft.composer.text, "An unsent draft");
	assert_eq!(prompt_texts(&chat.wire(4), "s1"), ["Take this /btw side conversation into \
	                                                account:\n\nQ: Is it slow?\n\nA: Yes, by 3 \
	                                                ms."]);

	for (answer, passed) in [
		("The limit is adjustable.\n\n<inject/>", "Set the limit to five"),
		("The limit is adjustable. <inject>Use a cache</inject>", "Use a cache"),
	] {
		let mut chat = Chat::with(init());
		chat.answered_aside("Set the limit to five", "fork", answer);
		assert_eq!(chat.running(), None, "an offer never sends itself");
		let id = chat.side_key();
		chat.act(&format!("main.e{id}.turn-0.offer.send"), "btw-pass", Value::Null);
		assert_eq!(prompt_texts(&chat.wire(4), "s1"), [passed]);
	}
}

#[test]
fn a_question_mark_is_typed_in_antigravity_and_alone_opens_the_shortcuts() {
	let mut chat = Chat::with(init());
	chat.press("?");
	assert_eq!(chat.app.draft.composer.text, "?");
	assert!(!chat.app.overlays.contains("help"));
	chat.press("enter");
	assert!(chat.app.overlays.contains("help"));
	assert!(chat.asides().is_empty());
}

#[test]
fn a_question_mark_asks_on_the_side_in_antigravity_only() {
	let mut chat = Chat::with(init());
	chat.submit("? why", Delivery::Interrupt);
	chat.aside_reply(Step::Fork, Ok(json!({"sessionId": "fork"})));
	assert_eq!(
		prompt_texts(&chat.wire(2), "fork")
			.last()
			.map(String::as_str),
		Some("why")
	);

	let mut other = Chat::with(json!({"protocolVersion": 1}));
	other.app.launch.agent.id = "claude".to_owned();
	other.submit("? why", Delivery::Interrupt);
	assert_eq!(other.prompted(1), ["? why"]);
	assert!(other.asides().is_empty());
}

#[test]
fn side_conversations_are_back_where_they_began_once_the_chat_reopens() {
	let state = tempfile::tempdir().expect("state");
	let mut chat = Chat::with(init());
	chat.app.launch.state_dir = state.path().to_owned();
	let prompt = |text: &str| Entry::User(crate::model::User::new(text.to_owned(), 0, 0));
	chat.answered_aside("Before anything?", "fork1", "Yes.");
	chat.app.transcript.push(prompt("first"));
	chat.answered_aside("Which file?", "fork2", "notes.md");
	chat.answered_aside("Which branch?", "fork3", "main");
	chat.app.transcript.push(prompt("after"));

	let mut again = Chat::with(init());
	again.app.launch.state_dir = state.path().to_owned();
	again.app.reopen(acp::SessionId::new("s1"));
	for (question, answer) in [("first", "Ready."), ("after", "Done.")] {
		again.update_in(
			"s1",
			json!({"sessionUpdate": "user_message_chunk",
			"content": {"type": "text", "text": question}}),
		);
		again.update_in(
			"s1",
			json!({"sessionUpdate": "agent_message_chunk",
			"content": {"type": "text", "text": answer}}),
		);
	}
	again.reply(|p| matches!(p, Pending::Load(_)), Ok(json!({})));
	let shown: Vec<_> = again
		.app
		.transcript
		.items()
		.iter()
		.filter_map(|item| match &item.entry {
			Entry::User(user) => Some(user.text.as_str()),
			Entry::Aside(aside) => Some(aside.latest().question.as_str()),
			_ => None,
		})
		.collect();
	assert_eq!(shown, ["Before anything?", "first", "Which file?", "Which branch?", "after"]);
	assert!(again.asides().iter().all(|aside| aside.folded));
}

#[test]
fn a_side_thought_folds_after_the_answer_and_is_never_sent_to_main() {
	let mut chat = Chat::with(init());
	chat.ask_aside("Which file?", "fork");
	chat.update_in(
		"fork",
		json!({"sessionUpdate": "agent_thought_chunk",
		"content": {"type": "text", "text": "Look up the tests before answering."}}),
	);
	chat.stream_in("fork", "notes.md");
	chat.aside_reply(Step::Ask, Ok(json!({"stopReason": "end_turn"})));
	let cx = Context {
		cwd:      &chat.app.launch.cwd,
		now:      0,
		terminal: &|_| None,
		name:     "Antigravity",
		version:  "",
		logo:     None,
	};
	let view = Main::new().nodes(&chat.app.transcript, &cx);
	let note = view
		.child_nodes()
		.iter()
		.find(|node| node.props()["role"] == "omp.btw.note")
		.expect("the side card");
	let section = note
		.child_nodes()
		.iter()
		.flat_map(Node::child_nodes)
		.find(|node| node.props()["role"] == "omp.thinking")
		.expect("a thought in the side card");
	assert_eq!(section.props()["collapsed"], true);
	assert_eq!(section.child_nodes()[1].props()["text"], "Look up the tests before answering.");
	chat.side_tool("btw-steer");
	let told = prompt_texts(&chat.wire(4), "s1");
	assert!(
		told
			.last()
			.is_some_and(|text| text.ends_with("A: notes.md"))
	);
	assert!(!told.iter().any(|text| text.contains("Look up the tests")));
}

#[test]
fn stopping_one_side_turn_does_not_make_its_late_fork_the_next_turn() {
	let mut chat = Chat::with(init());
	chat.submit("/btw why?", Delivery::Interrupt);
	chat.side_tool("btw-stop");
	chat.side_tool("btw-reply");
	chat.app.draft.composer.set("Tell me a little more", None);
	chat.press("enter");

	// The abandoned fork comes back while the second fork is still pending.
	chat.reply(
		|p| matches!(p, Pending::Aside { run: 0, step: Step::Fork }),
		Ok(json!({"sessionId": "old"})),
	);
	assert_eq!(chat.asides()[0].status, AsideStatus::Live);
	chat.aside_reply(Step::Fork, Ok(json!({"sessionId": "new"})));
	let sent = chat.wire(4);
	assert!(
		sent
			.iter()
			.any(|m| m["method"] == "session/close" && m["params"]["sessionId"] == "old")
	);
	assert!(
		!sent
			.iter()
			.any(|m| m["method"] == "session/prompt" && m["params"]["sessionId"] == "old")
	);
	let asked = prompt_texts(&sent, "new");
	assert_eq!(asked.last().map(String::as_str), Some("Tell me a little more"));
}

#[test]
fn side_fix_a_slash_path_stays_on_the_side_but_a_local_command_does_not() {
	let mut chat = Chat::with(init());
	chat.answered_aside("Which file?", "fork1", "The report.");
	chat.side_tool("btw-reply");
	let question = "/tmp/report.txt — where was this written?";
	chat.app.draft.composer.set(question, None);
	chat.press("enter");
	assert_eq!(chat.asides()[0].status, AsideStatus::Live);
	assert_eq!(chat.running(), None);
	chat.aside_reply(Step::Fork, Ok(json!({"sessionId": "fork2"})));
	assert_eq!(
		prompt_texts(&chat.wire(5), "fork2")
			.last()
			.map(String::as_str),
		Some(question)
	);

	chat.app.draft.composer.set("/tmp/other.txt", None);
	chat.press("enter");
	assert_eq!(chat.app.draft.composer.text, "/tmp/other.txt");
	chat.app.draft.composer.set("/help", None);
	chat.press("enter");
	assert!(chat.app.overlays.contains("help"));
}

#[test]
fn side_fix_a_deferred_offer_is_not_sent_to_a_replacement_chat() {
	for switch in [true, false] {
		let mut chat = Chat::with(init());
		chat.answered_aside(
			"What should change?",
			"fork",
			"Use a cache. <inject>Use a cache</inject>",
		);
		chat.app.set_mode(acp::SessionModeId::new("plan"));
		chat.pass_offer();
		assert!(!chat.asides()[0].latest().sent, "nothing has reached the session yet");
		chat.pass_offer();
		if switch {
			chat.submit("/new", Delivery::Interrupt);
		}
		chat.reply(|p| matches!(p, Pending::SetMode(_)), Ok(json!({})));
		if switch {
			chat.reply(|p| matches!(p, Pending::New(..)), Ok(json!({"sessionId": "s2"})));
			assert_eq!(chat.running(), None, "nothing was sent to the replacement");
		} else {
			assert!(chat.asides()[0].latest().sent);
			assert_eq!(prompt_texts(&chat.wire(5), "s1"), ["Use a cache"]);
			chat.answer(Some("Use a cache"), Ok(json!({"stopReason": "end_turn"})));
			assert_eq!(chat.running(), None, "a second tap did not send another prompt");
		}
	}
}

#[test]
fn side_fix_an_offer_with_a_file_mention_is_only_text() {
	let mut start = init();
	start["agentCapabilities"]["promptCapabilities"] = json!({"embeddedContext": true});
	let mut chat = Chat::with(start);
	std::fs::write(chat.app.launch.cwd.join("notes.txt"), "Only on disk.").unwrap();
	chat.answered_aside("What should change?", "fork", "<inject>Check @notes.txt</inject>");
	chat.pass_offer();
	assert_eq!(prompt_blocks(&chat.wire(4), "s1"), [
		json!({"type": "text", "text": "Check @notes.txt"})
	],);
}

#[test]
fn side_fix_a_deferred_slash_offer_is_literal_too() {
	let mut chat = Chat::with(init());
	chat.answered_aside("How do I restart?", "fork", "<inject>/new</inject>");
	chat.app.set_mode(acp::SessionModeId::new("plan"));
	chat.pass_offer();
	chat.reply(|p| matches!(p, Pending::SetMode(_)), Ok(json!({})));
	assert!(!chat.app.opening_session(), "the offer must not run Tern's /new");
	assert_eq!(prompt_blocks(&chat.wire(5), "s1"), [json!({"type": "text", "text": "/new"})]);
}

#[test]
fn side_fix_private_thoughts_do_not_reach_the_side_card() {
	let mut chat = Chat::with(init());
	chat.ask_aside("Which file?", "fork");
	for (text, audience) in [("Public thought", "user"), ("Private thought", "assistant")] {
		chat.update_in(
			"fork",
			json!({"sessionUpdate": "agent_thought_chunk", "content": {"type": "text",
				"text": text, "annotations": {"audience": [audience]}}}),
		);
	}
	assert_eq!(chat.asides()[0].latest().thought, "Public thought");
}

#[test]
fn side_fix_enter_during_a_rewind_keeps_the_edited_main_prompt() {
	let mut chat = Chat::with(init());
	let first = chat.app.transcript.items().len();
	chat.submit("Start on this", Delivery::Interrupt);
	chat.answer(Some("Start on this"), Ok(json!({"stopReason": "end_turn"})));
	chat.answered_aside("What now?", "fork", "Review the report.");
	chat.side_tool("btw-reply");
	chat.app.rewind(first);
	assert_eq!(chat.app.draft.composer.text, "Start on this");
	chat.press("enter");
	chat.reply(|p| matches!(p, Pending::New(..)), Ok(json!({"sessionId": "s2"})));
	assert!(chat.running().is_some(), "the edited prompt was not sent");
	assert_eq!(
		prompt_texts(
			&chat.wire_until(|sent| sent
				.iter()
				.any(|m| m["method"] == "session/prompt" && m["params"]["sessionId"] == "s2")),
			"s2"
		),
		["Start on this"]
	);
}

#[test]
fn side_fix_a_stopped_question_remains_context_for_the_follow_up() {
	let mut chat = Chat::with(init());
	chat.ask_aside("Which file?", "fork1");
	chat.side_tool("btw-stop");
	chat.side_tool("btw-reply");
	chat.app.draft.composer.set("Please try that again", None);
	chat.press("enter");
	chat.aside_reply(Step::Fork, Ok(json!({"sessionId": "fork2"})));
	let texts = prompt_texts(&chat.wire(6), "fork2");
	assert!(texts[0].ends_with("Q: Which file?"), "{texts:?}");
	assert_eq!(texts[1], "Please try that again");
}

#[test]
fn side_fix_follow_ups_carry_earlier_images_within_the_prompt_limit() {
	for new_image in [false, true] {
		let mut start = init();
		start["agentCapabilities"]["promptCapabilities"] = json!({"image": true});
		let mut chat = Chat::with(start);
		chat.app.agent.images.max_images = Some(1);
		chat.attach_image(vec![1, 2]);
		chat.answered_aside("What's in this screenshot?", "fork1", "A dock.");
		chat.side_tool("btw-reply");
		chat.app.draft.composer.set("What color is it?", None);
		if new_image {
			chat.attach_image(vec![3, 4]);
		}
		chat.press("enter");
		chat.aside_reply(Step::Fork, Ok(json!({"sessionId": "fork2"})));
		let wire = chat.wire(5);
		let images: Vec<_> = prompt_blocks(&wire, "fork2")
			.iter()
			.filter(|block| block["type"] == "image")
			.map(|block| block["data"].as_str().unwrap())
			.collect();
		assert_eq!(images, [if new_image { "AwQ=" } else { "AQI=" }]);
	}
}

#[test]
fn side_fix_a_picture_alone_is_a_valid_follow_up() {
	let mut start = init();
	start["agentCapabilities"]["promptCapabilities"] = json!({"image": true});
	let mut chat = Chat::with(start);
	chat.answered_aside("Which file?", "fork1", "The report.");
	chat.side_tool("btw-reply");
	chat.attach_image(vec![1, 2]);
	chat.press("enter");
	assert_eq!(chat.asides()[0].status, AsideStatus::Live);
	chat.aside_reply(Step::Fork, Ok(json!({"sessionId": "fork2"})));
	assert!(
		prompt_blocks(&chat.wire(5), "fork2")
			.iter()
			.any(|b| b["data"] == "AQI=")
	);
}

#[test]
fn side_fix_only_a_trailing_offer_outside_code_can_be_sent() {
	use crate::model::offer;

	for answer in [
		"Here is `<inject>an example</inject>` in prose.",
		"```\n<inject/> \n```\nThen continue.",
		"Use <inject>a cache</inject> if it fits.",
		"~~~md\n<inject>an unclosed example</inject>",
		"    <inject/>",
		"An opening `<inject>` is code, not the start of this </inject>",
		r"The marker is escaped: \<inject/>",
	] {
		assert!(offer(answer, "question").is_none(), "{answer}");
	}
	assert!(offer("Example: `<inject/>`.\n\n<inject>Do the work</inject>\n", "question").is_some());
}

#[test]
fn side_fix_panes_keep_distinct_cards_for_the_same_session() {
	let state = tempfile::tempdir().unwrap();
	let pane = || {
		let mut chat = Chat::with(init());
		chat.app.launch.state_dir = state.path().to_owned();
		chat
	};
	let mut left = pane();
	let mut right = pane();
	left.answered_aside("The left question?", "left", "Left answer.");
	right.answered_aside("The right question?", "right", "Right answer.");
	let mut reopened = pane();
	reopened.load_side_session("s1");
	assert_eq!(
		reopened
			.asides()
			.iter()
			.map(|aside| aside.latest().question.as_str())
			.collect::<Vec<_>>(),
		["The left question?", "The right question?"],
	);
}

#[test]
fn side_fix_deleting_a_session_also_deletes_its_side_cards() {
	let state = tempfile::tempdir().unwrap();
	let mut chat = Chat::with(init());
	chat.app.launch.state_dir = state.path().to_owned();
	chat.answered_aside("Which file?", "fork", "The report.");
	chat.load_side_session("s2");
	let old = acp::SessionId::new("s1");
	for deleted in [false, true] {
		chat.app.request(
			acp::AGENT_METHOD_NAMES.session_delete,
			&acp::DeleteSessionRequest::new(old.clone()),
			Pending::Delete(old.clone()),
		);
		let result = if deleted {
			Ok(json!({}))
		} else {
			Err(RpcError::new(-32603, "not deleted"))
		};
		chat.reply(|p| matches!(p, Pending::Delete(_)), result);
		let mut reopened = Chat::with(init());
		reopened.app.launch.state_dir = state.path().to_owned();
		reopened.load_side_session("s1");
		assert_eq!(reopened.asides().is_empty(), deleted);
	}
}

#[test]
fn side_fix_an_inserted_steer_keeps_a_cards_replay_anchor() {
	let state = tempfile::tempdir().unwrap();
	let mut chat = Chat::with(init());
	chat.app.launch.state_dir = state.path().to_owned();
	chat.submit("Start", Delivery::Interrupt);
	chat.answered_aside("How?", "fork", "Carefully.");
	chat.submit("Steer", Delivery::Interrupt);
	chat.answer(Some("Start"), Ok(json!({"stopReason": "end_turn"})));
	chat.answer(None, Ok(json!({"stopReason": "end_turn"})));
	chat.submit("After", Delivery::Interrupt);

	let order = |chat: &Chat| -> Vec<String> {
		chat
			.app
			.transcript
			.items()
			.iter()
			.filter_map(|item| match &item.entry {
				Entry::User(user) => Some(user.text.clone()),
				Entry::Aside(aside) => Some(aside.latest().question.clone()),
				_ => None,
			})
			.collect()
	};
	assert_eq!(order(&chat), ["Start", "Steer", "How?", "After"]);
	let mut reopened = Chat::with(init());
	reopened.app.launch.state_dir = state.path().to_owned();
	reopened.app.reopen(acp::SessionId::new("s1"));
	for (i, text) in ["Start", "Steer", "After"].into_iter().enumerate() {
		reopened.update_in(
			"s1",
			json!({"sessionUpdate": "user_message_chunk",
			"messageId": format!("p{i}"), "content": {"type": "text", "text": text}}),
		);
		reopened.stream_in("s1", "Okay.");
	}
	reopened.reply(|p| matches!(p, Pending::Load(_)), Ok(json!({})));
	assert_eq!(order(&reopened), order(&chat));
}

#[test]
fn side_fix_cards_left_by_a_rewind_only_let_you_copy_and_fold() {
	let mut chat = Chat::with(init());
	chat.submit("Start", Delivery::Interrupt);
	chat.answer(Some("Start"), Ok(json!({"stopReason": "end_turn"})));
	chat.answered_aside("Which file?", "fork", "<inject>Use the report</inject>");
	let second = chat.app.transcript.items().len();
	chat.submit("Continue", Delivery::Interrupt);
	chat.answer(Some("Continue"), Ok(json!({"stopReason": "end_turn"})));
	let mut view = Main::new();
	let cwd = chat.app.launch.cwd.clone();
	let cx = Context {
		cwd:      &cwd,
		now:      0,
		terminal: &|_| None,
		name:     "Antigravity",
		version:  "",
		logo:     None,
	};
	let actions = |root: &Node<Msg>| {
		fn visible(node: &Node<Msg>, keys: &mut Vec<String>) {
			if let Some(key) = node.props().get("key").and_then(Value::as_str)
				&& (key.starts_with("btw-")
					|| node.props().get("role").and_then(Value::as_str) == Some("omp.btw.inject.action"))
			{
				keys.push(key.to_owned());
			}
			for child in node.child_nodes() {
				visible(child, keys);
			}
		}
		let mut keys = Vec::new();
		visible(root, &mut keys);
		keys
	};
	assert_eq!(actions(&view.nodes(&chat.app.transcript, &cx)), [
		"btw-reply",
		"btw-steer",
		"btw-copy",
		"btw-fold",
		"send"
	],);
	chat.app.rewind(second);
	chat.reply(|p| matches!(p, Pending::New(..)), Ok(json!({"sessionId": "s2"})));
	assert_eq!(actions(&view.nodes(&chat.app.transcript, &cx)), ["btw-copy", "btw-fold"]);
}
