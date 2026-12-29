<div class="pot"><img src="mark.svg" alt="" width="88" height="88"><h1>Let it stew. You hold the lid.</h1></div>

<p class="lead">Stewpot runs AI agents on your own computer or server. Every tool call goes through one policy, every command an agent runs is in a sandbox, and every session is a log you can resume, rewind and check.</p>

<div class="go"><a class="main" href="quick-start.html">Quick start</a><a href="https://github.com/abhirathore2006/stewpot">Source on GitHub</a></div>

```sh
cargo build --release -p stewpot-cli
./target/release/stewpot run "summarise this repo"
```

> Stewpot is a pre-release. You build it from source, and the protocol will still change. The sandbox works on macOS
> and Linux, not on Windows yet.

## What it does

<dl class="does">
<dt>Asks before it acts</dt>
<dd>Pick how much an agent may do alone. In <a href="auto-mode.html">auto mode</a>, a second model checks each call before it runs. What you deny stays denied in every mode.</dd>
<dt>Keeps working when you leave</dt>
<dd><a href="agents.html">Named agents</a> message each other, share tasks and follow a lead agent. <a href="notifications.html">Schedules</a> and <a href="webhooks.html">webhooks</a> start work without you.</dd>
<dt>Goes where you are</dt>
<dd>Use the terminal, the <a href="web-app.html">web app</a> on your phone, or <a href="remote.html">another computer</a>. They all show the same sessions.</dd>
<dt>Fits in your program</dt>
<dd><a href="sdks.html">SDKs</a> for TypeScript, Python and Rust, and the <a href="standards.html">standards</a> other harnesses use: MCP, ACP, A2A, AG-UI and Agent Plugins.</dd>
<dt>Says what it cannot stop</dt>
<dd>The <a href="threat-model.html">threat model</a> lists the known holes too.</dd>
</dl>
