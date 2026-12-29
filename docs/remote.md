# Remote access

Remote access lets you work with a Stewpot on another computer from your own terminal.

**Applies to:** the command line. In a browser or on a phone, use the [web app](web.md). The [desktop app](desktop.md#which-stewpot-it-opens) opens other computers too.

Commands run, and files stay, on the server.

## Before you start

- A [service](deploy.md) runs on the server with `--web` or `--ws`.
- Its address has HTTPS with a valid certificate. Without encryption, only an address of this computer is accepted, such as [a tunnel with ssh](deploy.md).
- Stewpot is installed on both computers.

## Connect

1. On the server, make a link. It works once, for 10 minutes.

   ```sh
   stewpot web login
   ```

2. On your computer, connect. `--name` is what you call the server, and `--folder` is the folder there to work in. Paste the link when asked.

   ```sh
   stewpot connect --name pot --folder /work
   ```

   ```text
   Connected to pot (https://pot.example.com).
   Start a session there in /work: stewpot --remote
   ```

3. Work there.

   ```sh
   stewpot --remote
   stewpot --remote run "Fix the failing test"
   stewpot --remote resume last
   ```

> **Warning: exposure of secrets.** Whoever has the link before you use it can sign in. Stewpot refuses it as an argument, where other programs could read it. Paste it, or pipe it in.

With several servers, name one: `--remote=pot`. `STEWPOT_REMOTE=pot` makes it the default, and `--remote=` with nothing after it means this computer.

A service with only `--ws` works too: `stewpot connect wss://…` takes a token from `stewpot token issue --preset interactive`. `--ca cert.pem` trusts a certificate of your own.

## Disconnect

- On your computer: `stewpot disconnect pot` signs it out.
- On the server: `stewpot web devices` lists all sign-ins, and `stewpot web revoke` ends one.

A sign-in lasts 30 days. It is stored in `auth/remotes.json` in Stewpot's folder, readable only by you.

## What works with --remote

`run`, `resume`, `sessions`, `inbox`, `usage`, `context`, `rewind`, `review`, `btw`, `attempts`, `copies`, `events`, `explain`, `simulate`, `agents`, `artifacts`, `memory`, `untrusted`, `changes`, `masking`, `guardrails`, `schedules`, `board`, `approvals` and `dictation`. Others say that they work only on the computer they run on. To [commit and push](review.md#commit), use a terminal on the server, or the web app.

## When the link drops

The command line connects again and goes on after the last event that it saw. A message is not run twice, and a request for approval can still be answered. Closing your computer does not stop the work: `stewpot --remote resume last` joins it again.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `this computer is not signed in to another Stewpot; run: stewpot connect` | No server is known, or you signed out | Connect again |
| `… is not encrypted` | The address begins with `http://` or `ws://` and is not of this computer | Use HTTPS, or a tunnel |
| `this command works on the computer it runs on, so run it there and not with --remote` | The command is not in the list above | Run it on the server |
| `is not an address like https://pot.example.com` | What you pasted is not the link of `stewpot web login` | Make a new link and paste all of it |
