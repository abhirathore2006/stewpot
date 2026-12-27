# Hiding sensitive information

Files, commands and people put keys and personal data where an agent reads them. Stewpot recognises common forms and takes them
out before they are stored, shown, or sent to a model, to telemetry or to a server.

Keys you gave Stewpot itself, such as model keys and [credentials](credentials.md), are always hidden everywhere. What follows is
about values nobody told Stewpot of.

**It lowers the risk, and cannot remove it.** A pattern finds what looks like a key. [What it misses](#what-it-finds-and-what-it-misses)
is written down below. Do not give an agent files it must not see; a deny rule keeps them away for certain.

## What you see

```
$ stewpot run "what is in .env?"
  Sensitive: credential given by name, hidden
It sets DB_PASSWORD to [REDACTED assigned] and PORT to 8080.
```

A mark names the form and never the value. Each event with something found is followed by a `sensitive.found` event that counts
it by form.

## The rules

Credentials are hidden from the start. Personal data is left alone until you choose it, because most work with code needs the
addresses in it.

| Kind | What it covers |
| --- | --- |
| `credentials` | Private keys; keys and tokens of AWS, GitHub, GitLab, Slack, Stripe, Google, model providers, package registries and other services; JWTs; passwords in addresses; `Authorization` headers; what is given to a name such as `password`, `token` or `api_key` |
| `email` | Email addresses, without `example.com` and the like |
| `phone` | Numbers with `+` and a country, and North American ones with separators |
| `card` | Payment card numbers, by issuer, length and check digit |
| `bank_account` | IBANs, by country, length and check digits |
| `national_id` | Aadhaar, CPF, SIN, DNI and NIE, NIR and the German tax ID, by their check digits; US SSN and UK National Insurance numbers, by their form |

```toml
# ~/.stewpot/config.toml
[masking.kinds]
email = "stand_in"
card = "refuse"
jwt = "report"                                        # one form, before the rule for its kind
phone = { action = "hide", where = ["telemetry"] }    # only there

[[masking.patterns]]
name = "customer"
pattern = "CUST-[0-9]{6}"

[[masking.patterns]]
name = "project"
words = ["Blue Heron", "Night Owl"]
```

| Action | What happens |
| --- | --- |
| `off` | It is not looked for |
| `report` | It stays, and is counted |
| `stand_in` | `[stand-in email 3f9a2c81d0]` takes its place. The same value always gets the same one, so the agent can tell two people apart without knowing who they are |
| `hide` | `[REDACTED email]` takes its place |
| `refuse` | A request with it is not sent, a call that would send it out does not run, and any other text with it is withheld as a whole |

`where` names the places. Without it a rule holds in all four:

| Place | What it covers |
| --- | --- |
| `model` | Every request to a model provider: the conversation, summaries, and what the reviewer sees. Also what an [external agent](external-agents.md) gets from Stewpot |
| `stored` | The session's log, what clients see, and with it what the model reads later. It includes `model` |
| `telemetry` | What goes to [telemetry](telemetry.md), which is taken from the log |
| `outside` | What a call gives to MCP servers, tools of clients, and other tools with network access, and what is sent to [remote agents](external-agents.md#remote-agents) |

Your own patterns are looked for in each line by itself, and hidden unless they say otherwise. They use the
[syntax of Rust's `regex`](https://docs.rs/regex/latest/regex/#syntax), which is always linear in time.

```bash
stewpot masking                              # what is looked for, and what happens to it
stewpot masking try "to ann@corp-mail.org"   # try a text; --file and - work too
stewpot masking try --session ID             # what a past session holds, and where
stewpot masking set email hide               # write a rule into config.toml
stewpot run --mask email=hide "…"            # for one session
```

`try` stores nothing and asks no model. For a past session it lists the events and the forms, never the values.

## Who decides

The administrator's file, `/etc/stewpot/config.toml`, takes the same `[masking]` part. For each form and place it is the least
there is: your file, a project and a client can be as strict or stricter. Patterns in it cannot be taken out.

- **You** replace the defaults, also with something looser, down to what the administrator set.
- **A project** you trust can only make it stricter.
- **A client** (`masking` in `session/create`, `--mask`) can hide more. Anything looser than `hide` everywhere needs the
  `change_mode` scope.
- **A session that names no configuration**, as SDKs do, still hides credentials and follows the administrator.

A rule with a mistake in your file or the administrator's stops sessions from starting, and says why. In a project it is
skipped, and the session says so.

## Your own words

What you type is treated like everything else. A password you paste is hidden before it is stored, so the agent cannot use it
either. Put it in a file or a variable and tell the agent where it is, or store it as a [credential](credentials.md). With
`refuse` the message is not sent at all, and you are told why.

## Putting values back

Stewpot keeps no list of values. A stand-in is made from the value and a random key in `~/.stewpot/masking.key`, so nobody can
work out the value from the stand-in without that key. It is the same in every session on this computer, for as long as the key
is there. So somebody who reads several logs can see that the same person appears in them.

The value goes back in one case only: `core.edit`, in the file the value is in, on a line that stays as it was. The agent can
move, indent or remove such a line and change everything around it. A line with a hidden value cannot be changed next to the
mark, because `url = "https://elsewhere/[stand-in …]"` would carry the value to another place. An edit that leaves the mark out
works on such lines too.

Nowhere else is a value put back:

| Where | What happens |
| --- | --- |
| Commands | A command with a mark in it does not run. Where a command takes a value cannot be known |
| MCP servers, tools of clients, scripts of code mode | They get the mark as text |
| New files, and other files than the one with the value | The edit is refused, so a mark is never written in place of a value |

An agent that can run commands can still use a value without seeing it, for example `curl -H "Authorization: Bearer $TOKEN"`,
within what the sandbox and the policy allow. An agent that guesses a value can write it to a file, read it back and compare the
stand-ins. Use `hide` for what can be guessed, such as a phone number.

## Where the values stay

In your files, and in what Stewpot keeps to go back to them: the checkpoints of `stewpot rewind` and own copies hold files as they
were, because anything else would destroy them. They are in `~/.stewpot`, which only you can read and tools cannot. Logs from before
masking also keep what is in them; `stewpot masking try --session ID` shows whether that is something.

## What it finds and what it misses

Measured on 27 December 2026 with `cargo run --release -p stewpot-core --example scan`, which prints places and never values.

| Text | Size | Credentials found | With personal data |
| --- | --- | --- | --- |
| Stewpot's own source and documents | 158,000 lines | 28, all made up for tests and examples | And 43 more, also made up |
| The source of 640 published Rust packages | 13.3 million lines | 90 | And 10,100 email addresses, 34 phone numbers, 7 card numbers, 1 national ID |
| A Python installation with its packages | 15.1 million lines | 333 | And 8,000 email addresses, 670 phone numbers, 30 card numbers, 20 others |

In samples of these the finds were examples in documents and tests (`scott:tiger@localhost`), sample keys, and a few values that
are called a token but are none, such as `"NextToken"` in recorded answers. Hashes, UUIDs, lock files and code that only names a
password are left alone. The phone numbers are mostly not phone numbers: coordinates and tables of figures look the same. Long
numbers without groups are not taken for cards, or random numbers would be.

It looks at about 40 to 100 MB a second, and a text made to be slow does not change that.

Of 35 made-up examples written the way people and programs write them, 21 are found. These are not:

- A password without a name: `use q8!pLm2zR to log in`, `sshpass -p …`, `curl -u app:…`.
- A short password, one of words only, or one with spaces: `password: hunter2`, `correct-horse-battery`.
- Phone numbers without a country, account numbers other than IBANs, a SIN or SSN without its separators.
- Names, street addresses and dates of birth. No pattern tells them from other words.
- Values written another way: backwards, spelled out, split over several fields, or encoded. One layer of base64 is looked into.
- A value of a known form with `example`, `your` or a long run of one character in it, because that is how examples look.

These parts are not looked at:

- **Files.** Masking changes what is read out of them, not the files. Copies kept for [rewind](rewind.md) and
  [own copies](copies.md) are as the files were.
- **What a command does.** It works with the real values. Only its output is masked.
- **Hooks** on this computer get a call as the agent made it.
- **What an external agent does by itself.** It reads files as they are and may send them where it can reach.
- **Pictures** that you [attach](attachments.md), and other files that are not text. The session says so at the first picture. The text of a
  PDF is looked at, and one with hidden values is only kept and sent as masked text. An administrator can forbid both.
- **Descriptions of tools** that an MCP server gives.
- **Sessions from before.** Their logs stay as they are, or their chain of hashes would break, and clients see what is in them. What
  is sent to a model from them is masked. `stewpot masking try --session` shows what they hold.

When you are asked about an edit, the comparison with the file is masked too, before anything is compared: a value that is hidden
over several lines leaves a mark in each. A changed value shows as a changed line with the same mark on both sides.

Memory and artifacts are looked at before they are saved: a memory is masked, and an artifact with hidden values is refused.
Subagents, agents, schedules, background tasks, code mode and [replays](replay.md) go through the same places. Rules given to one
session with `--mask` pass to its subagents, and not to a schedule it makes.
