//! A short example for each group of functions. The parts are in docs/sdk-reference.md, and the tests run all of it.
//!
//! `cargo run -p stewpot --example groups -- wss://pot.example.com:7341 /work/shop` runs it against your own service,
//! with a token in `STEWPOT_TOKEN`. It makes a session, an agent and a schedule, and removes them.

use serde_json::json;
use stewpot::protocol::methods::ProgramNotify;
use stewpot::protocol::*;
use stewpot::{args, attachment, fold_activity, ApprovalAnswer, Client, ClientHook, ClientTool, Error, Extension, HookAnswer};
use stewpot::{MemoryKeeper, ModelReply, ModelStream, ModelsAbout, Parts, ProgramError, ProgramModelRequest, Verdict};

const PDF: &[u8] = b"%PDF-1.7\n1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n3 0 obj\n<< /Type /Page /Contents 4 0 R /Resources << /Font << /F1 << /Subtype /Type1 >> >> >> >>\nendobj\n4 0 obj\n<< /Length 25 >>\nstream\nBT /F1 9 Tf (plums) Tj ET\nendstream\nendobj\ntrailer\n<< /Root 1 0 R >>\n%%EOF";

/// `ask` puts a yes-or-no question to a person.
pub async fn groups(client: &Client, workspace: &str, ask: fn(&str) -> bool) -> Result<Vec<String>, Error> {
    let mut said = vec![];
    // -- sessions
    let params = SessionCreateParams { workspace: workspace.into(), mode: Some(Mode::Manual), name: Some("greeting".into()), ..Default::default() };
    let session = client.sessions().create(params).await?;
    let turn = session.run("Say hello", None).await?;
    said.extend(turn.result);
    // -- approvals
    let (c, id) = (client.clone(), session.id().clone());
    session
        .answer_approvals(move |e| {
            let (c, session_id) = (c.clone(), id.clone());
            async move {
                let EventKind::ApprovalRequested { request_id, tool, summary, .. } = e.kind else { return ApprovalDecision::Reject.into() };
                let answer = |what: &str| if ask(what) { ApprovalDecision::AllowOnce } else { ApprovalDecision::Reject };
                if tool != "core.edit" {
                    return answer(&summary).into();
                }
                // What the edit would change, and the state of the file that this is about.
                match c.approvals().preview(ApprovalPreviewParams { session_id, request_id }).await {
                    Ok(shown) => ApprovalAnswer { decision: answer(&shown.diff), seen: Some(shown.state), reason: None },
                    Err(_) => ApprovalDecision::Reject.into(),
                }
            }
        })
        .await?;
    // -- a tool of yours
    let input = json!({"type": "object", "properties": {"fruit": {"type": "string"}}, "required": ["fruit"]});
    let price = ClientTool::new("app.price", "Price of a kilo of fruit", input, CapabilityDecl::read_only(), |input| async move {
        Ok(json!({"fruit": input["fruit"], "euros": 3}).to_string())
    });
    session.register_tool(price).await?;
    // -- a hook of yours
    let careful = ClientHook::new("careful")
        .tools(["core.shell", "app.*"])
        .before(|call| async move {
            match call.input["command"].as_str().unwrap_or_default() {
                c if c.contains("rm -r") => HookAnswer::Reject("delete files one by one".into()),
                c if c.starts_with("git push") => HookAnswer::Ask("this leaves the computer".into()),
                _ => HookAnswer::Continue,
            }
        })
        .after(|call| async move { println!("{} {:?}", call.tool, call.outcome) });
    session.add_hook(careful).await?;
    // --
    session.run("Change the greeting, and keep what you learned", None).await?;
    // -- activity
    let events = session.read_events(Default::default()).await?.events;
    let activity = fold_activity(&events);
    said.extend(activity.calls.iter().map(|c| format!("{}: {:?} after {:?} ms, {:?}", c.tool, c.state, c.ms, c.decided.as_ref().map(|d| d.source))));
    said.extend(activity.model_calls.iter().map(|m| format!("{} {} {:?}", m.model, m.usage.output_tokens, m.usage.cost_usd)));
    said.extend(activity.waiting.iter().map(|w| format!("waits for you: {}", w.text)));
    // -- commands
    for c in session.commands().list().await?.commands {
        said.push(format!("/{} {}: {}", c.name, c.hint, c.description));
    }
    // `session.send_command("release", "1.4")` starts one.
    // -- files
    let found = session.files().find("notes").await?;
    let file = session.files().read(args::FilesRead { path: found.paths[0].clone() }).await?;
    said.extend(file.content);
    // -- attachments
    let look = session.run_with("What does this say?", vec![attachment("menu.pdf", PDF)], None).await?;
    for e in &look.events {
        if let EventKind::TurnStarted { attachments, .. } = &e.kind {
            let (info, content) = session.attachment(&attachments[0].id).await?;
            said.push(format!("{:?}: {} bytes", info.name, content.len()));
        }
    }
    // -- review
    let changed = session.review().get(Default::default()).await?.files;
    let first = &changed[0];
    said.push(first.diff.clone());
    let comment = args::ReviewComment { path: first.path.clone(), line: Some(1), state: first.state.clone(), text: "Is this polite?".into(), ..Default::default() };
    session.review().comment(comment).await?;
    session.review().send(args::ReviewSend { text: Some("Please look at my comments.".into()) }).await?;
    // -- questions
    let answer = |request_id: String| async {
        let content = json!({"size": "large"}).as_object().cloned();
        session.questions().respond(args::QuestionsRespond { request_id, action: QuestionAction::Accept, content }).await
    };
    // --
    assert!(answer("none".into()).await.is_err());
    // -- tasks
    for task in session.tasks().list().await?.tasks {
        if task.state == TaskState::Working {
            session.tasks().cancel(task.task_id).await?;
        }
    }
    // Three subagents at once, without a model that decides it. The result is in the scratchpad when the task is done.
    let tasks = ["Check the tests", "Check the docs", "Check the licences"].map(String::from).to_vec();
    session.tasks().start_team(args::TasksStartTeam { pattern: TeamPattern::FanOut, tasks, agent: None, combine: None, criteria: None, reviewer: None, rounds: None, own_copy: None }).await?;
    // -- timers
    for timer in session.timers().list().await?.timers {
        said.push(format!("{} {}", timer.fires_at, timer.note));
        session.timers().cancel(timer.timer_id).await?;
    }
    // -- context
    for p in session.context().get().await?.parts {
        said.push(format!("{:?} {:?} {}", p.kind, p.name, p.tokens));
    }
    // -- scratch
    let notes = session.scratch().read("notes.md").await?;
    said.push(notes.content);
    // -- tools
    for tool in session.tools().list().await?.tools {
        said.push(format!("{}: {:?}", tool.name, tool.capabilities.effect));
    }
    // -- policy
    let why = session.policy().explain(args::PolicyExplain { tool: "core.read".into(), input: json!({"path": ".env"}) }).await?;
    said.push(format!("{:?}: {}", why.decision, why.reason));
    let reads = RuleSpec { id: "reads".into(), after_untrusted: false, matcher: MatcherSpec::Tool { tool: "core.read".into() } };
    let tried = session.policy().simulate(args::PolicySimulate { allow: vec![reads], ..Default::default() }).await?;
    said.push(format!("{} of {} earlier calls would end differently", tried.changed, tried.calls));
    // -- config
    let loaded = session.config().explain().await?;
    said.push(format!("{} rules, skills and servers loaded, {} not", loaded.items.len(), loaded.skipped.len()));
    // -- copies
    let own = client.sessions().create(SessionCreateParams { workspace: workspace.into(), own_copy: Some(true), ..Default::default() }).await?;
    let copy_id = own.info().copy.as_ref().expect("a copy").copy_id.clone();
    let changes = client.copies().diff(CopyDiffParams { copy_id: copy_id.clone(), ..Default::default() }).await?.changes;
    // Bring the changes back, and drop the copy.
    if !changes.is_empty() && ask(&format!("Take over {} files?", changes.len())) {
        client.copies().apply(CopyApplyParams { copy_id: copy_id.clone(), ..Default::default() }).await?;
    }
    own.close().await?;
    client.copies().discard(CopyDiscardParams { copy_id, unmerged: true }).await?;
    // -- snapshots
    let kept = client.snapshots().create(SnapshotCreateParams { workspace: workspace.into(), name: Some("before the move".into()) }).await?;
    // Later: what going back would change. The present is kept too, so going back can be undone.
    let back = client.snapshots().diff(SnapshotDiffParams { snapshot_id: kept.snapshot_id.clone(), ..Default::default() }).await?.changes;
    if !back.is_empty() && ask(&format!("Go back? {} files change.", back.len())) {
        let done = client.snapshots().restore(SnapshotRestoreParams { snapshot_id: kept.snapshot_id.clone(), ..Default::default() }).await?;
        said.push(format!("undo with {:?}", done.undo));
    }
    client.snapshots().delete(&kept.snapshot_id).await?;
    // -- artifacts
    for a in client.artifacts().list(ArtifactListParams { workspace: Some(workspace.into()) }).await?.artifacts {
        let page = client.artifacts().read(ArtifactReadParams { id: a.id, ..Default::default() }).await?;
        // The content is base64.
        said.push(format!("{}: {}", a.title, page.content));
    }
    // -- memory
    let query = MemoryListParams { workspace: workspace.into(), query: Some("greeting".into()), ..Default::default() };
    for m in client.memory().list(query).await?.entries {
        client.memory().erase(MemoryRef { workspace: workspace.into(), scope: m.scope, id: m.id, ..Default::default() }).await?;
    }
    // -- agents
    let of = SessionCreateParams { workspace: workspace.into(), ..Default::default() };
    let daily = DailyBudget { max_tokens: Some(100_000), ..Default::default() };
    client.agents().create(AgentSpec { name: "gardener".into(), session: of, daily: Some(daily), ..Default::default() }).await?;
    for m in client.agents().team().await?.members {
        said.push(format!("{}: {:?}", m.name, m.activity));
    }
    client.agents().delete("gardener").await?;
    // -- messages
    client.messages().send(MessageSendParams { to: session.id().clone(), text: "The plums are ripe.".into(), ..Default::default() }).await?;
    // -- shared_tasks
    let todo = SharedTaskAddParams { workspace: workspace.into(), title: "Pick the plums".into(), details: "The ripe ones.".into(), ..Default::default() };
    let todo = client.shared_tasks().add(todo).await?;
    client.shared_tasks().remove(todo.id).await?;
    // -- boards
    client.boards().set(BoardSetParams { workspace: workspace.into(), slots: Some(1), ..Default::default() }).await?;
    let next = SharedTaskAddParams { workspace: workspace.into(), title: "Water the plums".into(), details: "All three trees.".into(), queue: true, ..Default::default() };
    let next = client.shared_tasks().add(next).await?;
    for t in client.boards().get(workspace).await?.tasks {
        said.push(format!("{} {:?} {}", t.title, t.column, t.why.unwrap_or_default()));
    }
    client.boards().move_task(BoardMoveParams { id: next.id, to: TaskColumn::Done, before: None, unmerged: false }).await?;
    // -- schedules
    let nightly = ScheduleSpec {
        name: "nightly".into(),
        when: "cron:0 7 * * *".into(),
        time_zone: "Europe/Berlin".into(),
        prompt: "Look for dead links.".into(),
        workspace: workspace.into(),
        ..Default::default()
    };
    client.schedules().create(nightly).await?;
    client.schedules().pause("nightly").await?;
    for s in client.schedules().list().await?.schedules {
        said.push(format!("{} {:?} {}", s.spec.name, s.next_fire, s.history.len()));
    }
    client.schedules().delete("nightly").await?;
    // -- notifications
    for n in client.notifications().list().await?.notifications {
        said.push(format!("{} {}", n.created_at, n.message));
    }
    // -- inbox
    let items = client.inbox().list().await?.items;
    said.extend(items.iter().map(|i| format!("{:?} {:?} {}", i.kind, i.session.title, i.approvals + i.questions)));
    client.inbox().seen(InboxSeenParams { sessions: items.into_iter().map(|i| i.session.session_id).collect() }).await?;
    // -- dictation
    let speech = client.dictation().get().await?;
    if let Some(why) = speech.why {
        said.push(why);
    } else {
        // The recording is base64, and goes where it was shown to go or nowhere.
        let data = attachment("note.wav", &std::fs::read("note.wav").unwrap_or_default()).data;
        said.push(client.dictation().transcribe(DictationTranscribeParams { data, to: speech.to, ..Default::default() }).await?.text);
    }
    // -- usage
    let used = client.usage().get(UsageGetParams { workspace: Some(workspace.into()), ..Default::default() }).await?;
    said.extend(used.rows.iter().map(|r| format!("{} {} {:?} {} {:?}", r.day, r.model, r.purpose, r.usage.output_tokens, r.usage.cost_usd)));
    // -- models
    let models = client.models().list().await?;
    said.push(format!("{:?} {}", models.default, models.models.len()));
    // -- masking
    let masking: MaskingSpec = serde_json::from_value(json!({"kinds": {"email": "hide"}}))?;
    let hidden = client.masking().check(MaskingTryParams { text: Some("Write to anna@plums.org".into()), masking: Some(masking), ..Default::default() }).await?;
    said.extend(hidden.text);
    // -- guardrails
    let rules: GuardrailsSpec = serde_json::from_value(json!({"rule": [{"name": "no-prices", "at": ["answer"], "words": ["price"], "then": "refuse"}]}))?;
    let tried = GuardrailsTryParams { text: Some("The price is secret".into()), at: Some(GuardMoment::Answer), guardrails: Some(rules), ..Default::default() };
    said.push(format!("{:?}", client.guardrails().check(tried).await?.tried));
    // -- mcp
    for server in client.mcp().list().await?.servers {
        said.push(format!("{}: {:?}", server.name, server.state));
    }
    // -- external_agents
    let agents = client.external_agents().list().await?.agents;
    said.extend(agents.into_iter().filter(|a| a.enabled).map(|a| a.name));
    // -- changes
    for c in client.changes().list(ChangeListParams { limit: Some(20) }).await?.changes {
        said.push(format!("{} {} {:?} {:?} {} {}", c.ts, c.user, c.action, c.kind, c.name, c.hash));
    }
    // -- plugins
    for p in client.plugins().list().await?.plugins {
        said.push(format!("{} {} {:?} {:?}", p.name, p.enabled, p.does, p.problem));
    }
    // -- panels
    for p in client.panels().list(Default::default()).await?.panels {
        let shown = client.panels().show(PanelShowParams { plugin: p.plugin.clone(), name: p.name, session_id: None }).await?;
        said.push(format!("{} from the plugin {}: {} parts", p.title, p.plugin, shown.blocks.len()));
    }
    // -- telemetry
    for to in client.telemetry().get().await?.to {
        said.push(format!("{} {:?}", to.host, to.signals));
    }
    // -- settings
    for s in client.settings().list(SettingsListParams { workspace: Some(workspace.into()) }).await?.changeable {
        said.push(format!("{} from {}", s.key, s.from));
    }
    // -- themes
    let themes = client.themes().list().await?.themes;
    let look = client.themes().get(&themes[0].id).await?;
    said.push(format!("{} is {:?}: {} on {}", look.theme.name, look.theme.base, look.colors["text"], look.colors["ground"]));
    // -- flags
    for f in client.flags().list().await?.flags {
        said.push(format!("{}: {}", f.name, f.description));
    }
    // -- untrusted
    let files = client.untrusted().list(UntrustedListParams { workspace: Some(workspace.into()) }).await?.files;
    if !files.is_empty() && ask(&format!("Trust {}?", files.join(", "))) {
        client.untrusted().forget(UntrustedForgetParams { workspace: workspace.into(), files }).await?;
    }
    // -- attempts
    let usual = models.default.expect("a usual model");
    let who = AttemptSpec { model: usual.clone(), ..Default::default() };
    let session_params = SessionCreateParams { workspace: workspace.into(), ..Default::default() };
    let task = AttemptStartParams { session: session_params, text: "Say hello".into(), attachments: vec![], attempts: vec![who.clone(), who] };
    let attempts_id = client.attempts().start(task).await?.attempts_id;
    for a in client.attempts().get(&attempts_id).await?.attempts {
        let session_id = a.session.session_id;
        let look = AttemptDiffParams { attempts_id: attempts_id.clone(), session_id: session_id.clone(), against: None, files: vec![] };
        said.push(format!("attempt {} with {}: {} files changed", a.nth, a.model, client.attempts().diff(look).await?.files.len()));
        // `client.copies().apply` would bring its changes back. Here all of them go.
        client.sessions().close(&session_id).await?;
        client.copies().discard(CopyDiscardParams { copy_id: a.session.copy.expect("a copy").copy_id, unmerged: true }).await?;
    }
    // -- evaluations
    let check = EvaluationCheck { command: Some("test ! -e hello.tmp".into()), ..Default::default() };
    let test = session.evaluations().add_task(args::EvaluationsAddTask { name: Some("says-hello".into()), checks: Some(vec![check]), ..Default::default() }).await?;
    let start = EvaluationStartParams { tasks: vec![test.name.clone()], models: vec![usual], attempts: Some(5), preview: true, ..Default::default() };
    let plan = client.evaluations().start(start).await?;
    said.push(format!("{} runs, at most ${}", plan.runs, plan.max_cost_usd));
    // Without `preview` it begins, and `client.evaluations().get(run)` has the results so far.
    client.evaluations().delete(EvaluationDeleteParams { task: Some(test.name), run: None }).await?;
    // --
    session.interrupt().await?;
    session.delete().await?;
    Ok(said)
}

#[allow(dead_code)]
fn sum_up(messages: &[Message]) -> Result<String, String> {
    Ok(format!("{} messages about fruit", messages.len()))
}

/// What a connected program serves. The tests of the parts run the same with a model.
#[allow(dead_code)]
pub async fn serves<R>(client: &Client, keeper: impl MemoryKeeper, ask: fn(ProgramModelRequest, ModelStream) -> R) -> Result<(), Error>
where
    R: std::future::Future<Output = Result<ModelReply, ProgramError>> + Send + 'static,
{
    // -- models, memory and a reviewer
    let parts = Parts::new();
    parts.provider("mine", ModelsAbout { models: vec!["small".into()], ..Default::default() }, ask);
    parts.memory("shelf", keeper);
    parts.reviewer("careful", |call| async move {
        Ok(if call.proposed_action.effect == Effect::ReadOnly { Verdict::Allow } else { Verdict::Escalate("it changes something".into()) })
    });
    parts.summarizer("short", |conversation| async move { sum_up(&conversation.messages) });
    client.serve(&parts).await?;
    // --
    Ok(())
}

/// The program of a plugin. Stewpot starts it, so it is not run from here.
#[allow(dead_code)]
pub async fn program() -> Result<(), Error> {
    // -- the program of a plugin
    let pot = Extension::new();
    pot.command("status", |_, call| async move { Ok(format!("Look at the release {} and say what is missing.", call.text)) });
    pot.run().await
    // --
}

#[allow(dead_code)]
pub async fn tell(pot: &Extension) -> Result<(), Error> {
    // -- programs
    // For the program of a plugin alone, inside of what it serves. `Extension` answers and streams by itself.
    pot.call::<ProgramNotify>(ProgramNotifyParams { message: "Version 1.4 is out".into(), session_id: None }).await?;
    // --
    Ok(())
}

#[allow(dead_code)] // The tests call `groups` themselves.
#[tokio::main]
async fn main() -> Result<(), Error> {
    let mut args = std::env::args().skip(1);
    let url = args.next().expect("an address such as wss://pot.example.com:7341");
    let client = Client::connect_ws(&url, &std::env::var("STEWPOT_TOKEN").unwrap_or_default()).await?;
    let workspace = args.next().unwrap_or_else(|| ".".into());
    for line in groups(&client, &workspace, |_| false).await? {
        println!("{line}");
    }
    Ok(())
}
