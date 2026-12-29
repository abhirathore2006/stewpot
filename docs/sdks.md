# SDK guide

The SDKs let a program of yours start, control and watch agents.

There are three: `@stewpot/sdk` for TypeScript and JavaScript, `stewpot` for Python (with `asyncio`), and the `stewpot` crate for Rust. They speak the same protocol as the web app and the command line, and have a function for each of its methods. The [reference](sdk-reference.md) lists them with an example of each. This page is about what the SDKs do on top of that.

**Applies to:** SDK and Stewpot of the same version. Until 1.0 the protocol can change with each version.

There is no release of them yet. They are in the source of Stewpot:

| SDK | Folder | Needs |
| --- | --- | --- |
| TypeScript | `sdk/typescript` | Node 18 or newer. Build it with `npm install` and `npm run build` |
| Python | `sdk/python` | Python 3.9 or newer, and no other package |
| Rust | `crates/stewpot` | Rust 1.89 or newer |

The code below is cut out of programs that the tests run: [TypeScript](../sdk/typescript/examples/groups.ts), [Python](../sdk/python/examples/groups.py), [Rust](../crates/stewpot/examples/groups.rs).

## Connections

| | TypeScript | Python | Rust |
| --- | --- | --- | --- |
| Start Stewpot for this program | `Stewpot.spawn()` | `Stewpot.spawn()` | `Client::spawn(…)` |
| A service, here or elsewhere | `Stewpot.connect(url, token)` | `Stewpot.connect(url, token)` | `Client::connect_ws(url, token)` |
| The engine in this process | — | — | `Client::in_process(engine)` |

A token comes from `stewpot token issue` on the computer with the service. Without TLS the SDKs connect to this computer only. For a certificate of your own, give its authority as `ca`.

`Stewpot.spawn()` needs the `stewpot` program on the `PATH`. It gets `PATH`, `HOME` and what you name in `env`, so name the variables with keys of model providers there.

**A lost connection** is made again by itself, for up to ten minutes, also when the service restarts:

- Events go on after the last one seen, and `run` waits for the same turn.
- A call that takes an [idempotency key](repeating-calls.md) gets one, so it happens once. One that is not safe to repeat, such as `client.notifications.test`, fails with "may or may not have happened".
- `giveUpMs` (TypeScript) and `give_up` (Python, in seconds; Rust, a `Duration`) set another time. `reconnect: false` and `reconnect=False` turn it off.

Methods of a [feature](settings.md#turn-features-on-and-off) that is off fail with `method_not_found`. The result of `initialize` lists those that this client can call.

## What a session starts with

A session of an SDK has nothing that you do not name: no settings of the user or the project, no MCP servers, hooks, plugins, skills or memory. Name them in
`config_sources` when you create the session. What the administrator of the computer set holds in any case.

### Paths of the computer

A client whose token does not have `manage_config`, or is for single sessions or one agent, is not told where things are on the computer. Paths in
your home folder and in the folders of Stewpot, and next to the project, are `[a path of this computer]` in errors and in events. Those of the
session's own workspace, copy and scratchpads stay. So does what agents, tools and people say, and what somebody is asked to allow. An event that was changed
for this has no `hash`.

## Turns

`session.run` sends a message and waits for the end of the turn. `session.send` only sends it, and `session.events` gives everything
that happens as a stream. An answer in a form of your own needs `output_schema`.

## Teams

`session.tasks.startTeam` (`start_team` in Python and Rust) splits work over subagents, and no model has to decide that: all tasks at once (`fan_out`), one
after the other (`pipeline`), or one that works and one that checks (`review`). The answer is a background task. When its `task.updated` says that it is
completed, `result_ref` is the file with the whole result, for `session.scratch.read` without the `scratch:` in front.

The subagents have the rules, limits and budgets of the session. If a rule refuses `core.team` there, or the session has no such tool, nothing starts. The
agent of the session is not woken when the work is done. It hears of it at its next turn. After a restart of Stewpot the task is lost.

## Tools of yours

The agent calls a function of your program. The policy decides on it as on every other tool, by what it says it does.

```ts
await session.registerTool<{ fruit: string }>({
  name: "app.price",
  description: "Price of a kilo of fruit",
  inputSchema: { type: "object", properties: { fruit: { type: "string" } }, required: ["fruit"] },
  capabilities: { effect: "read_only" },
  handler: ({ fruit }) => ({ fruit, euros: 3 }),
});
```

```python
@tool(
    name="app.price",
    description="Price of a kilo of fruit",
    input_schema={"type": "object", "properties": {"fruit": {"type": "string"}}, "required": ["fruit"]},
    capabilities={"effect": "read_only"},
)
async def price(input, call):
    return {"fruit": input["fruit"], "euros": 3}

await session.register_tool(price)
```

```rust,ignore
let input = json!({"type": "object", "properties": {"fruit": {"type": "string"}}, "required": ["fruit"]});
let price = ClientTool::new("app.price", "Price of a kilo of fruit", input, CapabilityDecl::read_only(), |input| async move {
    Ok(json!({"fruit": input["fruit"], "euros": 3}).to_string())
});
session.register_tool(price).await?;
```

To show people more than a text, give a `ToolOutput`: `ToolOutput.blocks(text, blocks)`, and in Rust `ToolOutput::from(text).blocks(blocks)`. The blocks are
[those of panels](write-plugins.md#panels), without buttons and forms, and the model gets only the text. Clients get them as the event
`ui.block`, which always has a text form in `fallback_text`.

## Sandbox of yours

A program can confine what agents run, in place of the sandbox of the system: `sandboxProgram` of `Stewpot.spawn` (`sandbox_program` in Python and Rust).
Stewpot starts it once for each command, and `sandboxRequest()` (`sandbox_request`) tells it what to run and what that may touch.
[More about it](sandbox.md). With `sandboxContainer` (`sandbox_container`) each command gets [a container](sandbox.md#a-container-for-each-command) of that image instead.

## Models, memory and a reviewer of yours

A program that is connected can answer for models, keep memory, judge what agents do in auto mode, and sum up long conversations:

```ts
const parts = new Parts()
  .provider("mine", async (request, stream) => ask(request, stream), { models: ["small"] })
  .memory("shelf", keeper)
  .summarizer("short", (conversation) => sumUp(conversation.messages))
  .reviewer("careful", ({ proposed_action }) =>
    proposed_action.effect === "read_only" ? { verdict: "allow" } : { verdict: "escalate", reason: "it changes something" });
await client.serve(parts);
await client.sessions.create({ workspace, mode: "auto", model: "client.mine/small", memory: "shelf", reviewer: "careful", summarizer: "short" });
```

```python
parts = Parts()

@parts.provider("mine", models=["small"])
async def answer(request, stream):
    return await ask(request, stream)

@parts.reviewer("careful")
def judge(review):
    if review["proposed_action"]["effect"] == "read_only":
        return "allow"
    return "escalate", "it changes something"

@parts.summarizer("short")
async def shorter(conversation):
    return await sum_up(conversation["messages"])

parts.memory("shelf", keeper)
await client.serve(parts)
named = {"memory": "shelf", "reviewer": "careful", "summarizer": "short"}
await client.sessions.create(workspace=workspace, mode="auto", model="client.mine/small", **named)
```

```rust,ignore
let parts = Parts::new();
parts.provider("mine", ModelsAbout { models: vec!["small".into()], ..Default::default() }, ask);
parts.memory("shelf", keeper);
parts.reviewer("careful", |call| async move {
    Ok(if call.proposed_action.effect == Effect::ReadOnly { Verdict::Allow } else { Verdict::Escalate("it changes something".into()) })
});
parts.summarizer("short", |conversation| async move { sum_up(&conversation.messages) });
client.serve(&parts).await?;
```

What the functions get and give is the same as for [the program of a plugin](#the-program-of-a-plugin).

- **A session has to name them.** They are there for sessions of the same user, while your program is connected. After a lost connection the SDK offers
  them again, and what was open is asked again.
- **When your program stays away:** a model is asked a few times for about 20 seconds, then the turn ends with an error or goes on with the next of the
  `fallback_models`. A call that waits for the reviewer is refused after 5 seconds. Memory is not waited for, except by sessions that a service opens again in the
  first 10 seconds after its start: without it, the session goes on with what it was told when it was made.
- **`serve` says all that a client serves.** A second call takes the place of the first. Of two programs with a part of the same name, whoever came last is asked, and when
  that one goes, the other one again.
- **The reviewer comes after the rules.** What a deny rule closes stays closed. An error, no answer within a minute or an unclear one refuses the call.
- **A summary takes the place of a conversation that has become [too long](settings.md).** What the user said, the names of the changed files and the notes of the
  scratchpad are added to it, whatever your function gives. If it fails, gives nothing, takes longer than two minutes or writes more than would fit, the model
  does it, and `problem` of the event `context.compacted` says why.
- **Memory counts as untrusted content**, because Stewpot does not know who wrote it.
- **It needs a token with `administer`** that is not limited to single sessions. To choose a reviewer needs `change_mode`. A project's settings cannot name
  these models, and what the administrator of the computer locked stays.

## Hooks of yours

A hook has a function that is asked before a tool call, one that is told after it, or both. It sees the calls of the session and of
its subagents.

```ts
await session.addHook({
  name: "careful",
  tools: ["core.shell", "app.*"],
  before: (call) => {
    const { command = "" } = call.input as { command?: string };
    if (command.includes("rm -r")) return { decision: "reject", reason: "delete files one by one" };
    if (command.startsWith("git push")) return { decision: "ask", reason: "this leaves the computer" };
    return "continue";
  },
  after: (call) => console.log(call.tool, call.outcome),
});
```

```python
def before(call):
    command = call["input"].get("command", "")
    if "rm -r" in command:
        return {"decision": "reject", "reason": "delete files one by one"}
    if command.startswith("git push"):
        return {"decision": "ask", "reason": "this leaves the computer"}
    return None

def after(call):
    print(call["tool"], call["outcome"])

await session.add_hook("careful", tools=["core.shell", "app.*"], before=before, after=after)
```

```rust,ignore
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
```

What `before` can say:

| | |
| --- | --- |
| Nothing against it | The policy decides as it would without the hook |
| Refuse | The call does not run. The agent hears why |
| Ask | The user is asked, even if a rule allows the call |
| Another input | The tool gets that whole input instead. The policy looks at it like at the first one, and the hook is asked once more |

**A hook can only be stricter.** Nothing it says opens what a deny rule closes, or spares the user a question.

**No answer is a no.** The call is refused when your function throws, says something else, or takes longer than a minute
(`timeoutMs`, `timeout_ms`, `timeout`: ten minutes at most). The hook also stays with the session. While no program answers for it,
because yours ended or another one resumed the session, the calls it wants to see are refused. Add it again after `resume` and
`fork`, or take it away with `removeHook`.

When a second program adds a hook of the same name, only that one is asked from then on.

More about hooks:

- What is [hidden in the log](masking.md) is hidden from hooks. A call with a hidden part cannot get another input.
- After a lost connection or a restart, a function may be asked again about the same call.
- `after` is not told of calls that ended while the connection was away. They are in the log.
- Named agents and schedules have sessions of their own, without the hooks of yours. An
  [external agent](external-agents.md) runs its own tools, which hooks do not see.
- The [hooks](hooks.md) of the user and the project, which run programs, are another thing. Theirs are asked first.

## The program of a plugin

A plugin can have [a program that goes on running](write-plugins.md#a-program-that-goes-on-running). `Extension` is what it is made with. Stewpot starts it
and speaks to it over its input and output, so there is no address or token.

```ts
const pot = new Extension();
pot.command("status", async ({ text }) => `Look at the release ${text} and say what is missing.`);
await pot.run();
```

```python
pot = Extension()

@pot.command("status")
async def status(call):
    return f"Look at the release {call.text} and say what is missing."

asyncio.run(pot.run())
```

```rust,ignore
let pot = Extension::new();
pot.command("status", |_, call| async move { Ok(format!("Look at the release {} and say what is missing.", call.text)) });
pot.run().await
```

There is one function for each part of the manifest: `command`, `tool`, `hook`, `guardrail`, `provider`, `channel`, `speech`, `memory`, `telemetry` and `panel`. An error that is
thrown is the reason that people see. For a model or telemetry, `RetryLater` (in Rust `retry: true`) says that trying again may help. `call` asks Stewpot for
what the `api` in the manifest allows, and `onEvent` (`on_event`) gets the events of sessions that `events/subscribe` was called for.

`pot.flag("fast")` says whether [a flag of the plugin](plugins.md#flags-of-a-plugin) is on for what the handler was just asked. In Rust, ask the
`Extension` that the handler gets.

What it prints goes to its log. In Rust use `eprintln!`: the output belongs to Stewpot.

## What a session did

The apps show turns, calls with their time, model calls with tokens and cost, and what waits for a person. `ActivityFolder` works
the same out from events, one by one, and `foldActivity` from a list. `session.trace` gives the whole session as OpenTelemetry spans.

```ts
const activity = foldActivity((await session.readEvents()).events);
for (const c of activity.calls) console.log(`${c.tool}: ${c.state} after ${c.ms} ms, ${c.decided?.source}`);
for (const m of activity.modelCalls) console.log(m.model, m.usage.output_tokens, m.usage.cost_usd);
for (const w of activity.waiting) console.log("waits for you:", w.text);
```

```python
activity = fold_activity((await session.read_events())["events"])
for c in activity.calls:
    print(f"{c.tool}: {c.state} after {c.ms} ms, {c.decided and c.decided['source']}")
for m in activity.model_calls:
    print(m.model, m.usage["output_tokens"], m.usage.get("cost_usd"))
for w in activity.waiting:
    print("waits for you:", w.text)
```

```rust,ignore
let events = session.read_events(Default::default()).await?.events;
let activity = fold_activity(&events);
said.extend(activity.calls.iter().map(|c| format!("{}: {:?} after {:?} ms, {:?}", c.tool, c.state, c.ms, c.decided.as_ref().map(|d| d.source))));
said.extend(activity.model_calls.iter().map(|m| format!("{} {} {:?}", m.model, m.usage.output_tokens, m.usage.cost_usd)));
said.extend(activity.waiting.iter().map(|w| format!("waits for you: {}", w.text)));
```

## What the apps can do and the SDKs cannot

Closed on purpose:

| In the apps | From an SDK | Why |
| --- | --- | --- |
| Change a setting, after a code from the computer | Reads them: `client.settings.list` | No method of the protocol changes a setting, so no token can be used to loosen one |
| Commit the changes of a review | Reads the changes and sends comments: `session.review` | A commit runs Git with the name and rights of the user. The web app does it for a signed-in browser only |
| Sign in, see signed-in browsers, sign them out | A token from `stewpot token issue`, taken back with `stewpot token revoke` | Whoever holds a token cannot make another or see who else has one |
| Have a browser notified | Sees notifications, and sets where they are sent: `client.notifications` | The subscription belongs to a browser |

The microphone, the choice of a theme, the start page of a phone, and the desktop app's list of places belong to the apps and have no part in the
protocol.

For your own tests each SDK has a stand-in for Stewpot, scripts for a model, and recorded sessions that play again:
`@stewpot/sdk/testing`, `stewpot.testing` and `stewpot::testing`. A recording is the same file in all three.

The three SDKs differ in this:

- Only Rust can run the engine in its own process.
- In TypeScript, `ca` needs the `ws` package.
