# Remote access

Remote access lets you work with a Stewpot that runs on another computer, from a terminal, a browser or a phone.

```sh
# On the server:
stewpot service --web 127.0.0.1:7343 --web-url https://pot.example.com
stewpot web login                            # prints a link that works once
# On your laptop; paste the link when asked:
stewpot connect --name pot --folder /work    # /work is the folder on the server to work in
stewpot --remote                             # a session there, in the usual interface
stewpot --remote run "Fix the failing test"
stewpot --remote sessions
stewpot --remote resume last
stewpot disconnect pot                       # signs this laptop out
```

`run`, `resume`, `sessions`, `events`, `explain`, `simulate`, `agents`, `schedules`, `approvals`, `artifacts` and `memory` work with `--remote`. With several
servers, name one: `--remote=pot`. `STEWPOT_REMOTE=pot` makes it the default. Commands and files stay on the server.

When the link drops, the command line connects again and goes on after the last event it saw. A message is never run twice,
and a request for approval can still be answered. Commands give up after ten minutes without a link; the interface keeps
trying. Closing the laptop does not stop the work: `stewpot --remote resume last` joins it again.

The sign-in lasts 30 days, is in `~/.stewpot/auth`, and is listed by `stewpot web devices` on the server, where
`stewpot web revoke` ends it. Paste the link or token when asked, or pipe it in. It is refused as an argument. Addresses other than this
computer need HTTPS with a valid certificate; `--ca cert.pem` trusts one of your own. A service with only `--ws` works too:
`stewpot connect wss://…` takes a token from `stewpot token issue --preset interactive`.
