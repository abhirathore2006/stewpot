<div class="pot"><img src="mark.svg" alt="" width="88" height="88"><h1>Let it stew. You hold the lid.</h1></div>

<p class="lead">Stewpot runs AI agents on your own computer or server. You decide what they may do: each call of a tool is checked by one policy, commands run in a sandbox, and every session is a log that you can resume, review and undo.</p>

<div class="go"><a class="main" href="install.html">Install</a><a href="quick-start.html">Run your first session</a><a href="https://github.com/abhirathore2006/stewpot">Source on GitHub</a></div>

> **Pre-release.** There is no release to download. You build Stewpot from source, and the protocol (version 0.1) will still change. It runs on macOS and
> Linux. There is no build for Windows.

## In short

```sh
git clone https://github.com/abhirathore2006/stewpot && cd stewpot
cargo install --locked --path crates/stewpot-cli
stewpot login anthropic      # or openai, or chatgpt
cd ~/my-project
stewpot                      # opens a session in this folder
```

## Find what you need

<dl class="does">
<dt>You want an agent to work on your project</dt>
<dd><a href="quick-start.html">Run your first session</a>, then learn to <a href="review.html">review and commit</a> what it did, <a href="rewind.html">go back</a> to an earlier state, or let it work in <a href="copies.html">a separate copy</a>.</dd>
<dt>You want agents to work while you are away</dt>
<dd><a href="agents.html">Named agents</a>, <a href="work-board.html">a queue of tasks</a>, <a href="schedules.html">schedules</a> and <a href="webhooks.html">webhooks</a>. Follow them in <a href="web.html">the web app</a>, also on a phone.</dd>
<dt>You build your own tools or programs</dt>
<dd><a href="sdks.html">SDKs</a> for TypeScript, Python and Rust, <a href="write-plugins.html">plugins</a>, <a href="mcp.html">MCP servers</a> and <a href="hooks.html">hooks</a>.</dd>
<dt>You are responsible for security or run Stewpot for others</dt>
<dd><a href="permissions.html">Modes and rules</a>, <a href="administrator.html">rules for all users</a>, the <a href="threat-model.html">threat model</a> and the <a href="known-limits.html">known security limits</a>.</dd>
</dl>
