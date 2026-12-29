# Data masking

Data masking hides keys and personal data before text is stored, shown or sent. Files, commands and people put such values where an
agent reads them. Stewpot recognises common forms of them and takes
them out before they are stored, shown, or sent to a model, to telemetry or to a server.

**Applies to:** every session. Credentials are hidden from the start. Personal data is left alone until you choose it, because most
work with code needs the addresses in it. Keys you gave Stewpot itself, such as model keys and [credentials](credentials.md), are
always hidden, whatever the rules say.

> **Warning: exposure of secrets.** Masking lowers the risk and cannot remove it. It finds what looks like a key and misses the
> rest: `password: hunter2` is not found. Keep files that an agent must not see away from it with a [deny rule](permissions.md).

## What you see

The file `.env` holds `DB_PASSWORD=q8!pLm2zR` and `PORT=8080`:

```
$ stewpot run "what is in .env?"
→ core.read .env
✓ core.read (3 lines)
  Sensitive: value given to a password, secret or token, hidden
It sets DB_PASSWORD to [REDACTED assigned] and PORT to 8080.
```

The mark names the form and never the value. The value is not in the session's log. An event `sensitive.found` counts what was found
by form.

## Try a text

1. See what is looked for, and what happens to it.

   ```sh
   stewpot masking show --all
   ```

2. Try a text. `--file` and `-` for standard input work too. Nothing is stored, and no model is asked.

   ```sh
   stewpot masking try "to ann@corp-mail.org, password: q8!pLm2zR"
   ```

   ```
   to ann@corp-mail.org, password: [REDACTED assigned]
   found: value given to a password, secret or token, hidden
   ```

3. Choose what happens to a kind. This writes a rule into your `config.toml`, for sessions that start from now on.

   ```sh
   stewpot masking set email stand_in
   ```

4. Try the text again. The address is now `[stand-in email 72950b5aa7]`, with other digits on your computer.

| To | Command |
| --- | --- |
| Set a rule for one session | `stewpot run --mask email=hide "…"` |
| See what the log of a past session holds | `stewpot masking try --session ID`. It lists the events and the forms, never the values |

## The rules

| Kind | Forms | What it covers |
| --- | --- | --- |
| `credentials` | `private-key`, `aws-key`, `github-token`, `gitlab-token`, `slack-token`, `stripe-key`, `google-key`, `model-key`, `package-token`, `service-token`, `jwt`, `url-password`, `auth-header`, `assigned` | Private keys; keys and tokens of these services, of model providers and package registries; passwords in addresses; `Authorization` headers; what is given to a name such as `password`, `token` or `api_key` (`assigned`) |
| `email` | `email` | Email addresses, without `example.com` and the like |
| `phone` | `phone` | Numbers with `+` and a country, and North American ones with separators |
| `card` | `card` | Payment card numbers, by issuer, length and check digit |
| `bank_account` | `iban` | IBANs, by country, length and check digits |
| `national_id` | `us-ssn`, `gb-nino`, `in-aadhaar`, `br-cpf`, `ca-sin`, `es-dni`, `fr-nir`, `de-tax-id` | By their check digits; US SSN and UK National Insurance numbers by their form |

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
| `stand_in` | `[stand-in email 72950b5aa7]` takes its place. The same value always gets the same one, so the agent can tell two people apart without knowing who they are |
| `hide` | `[REDACTED email]` takes its place |
| `refuse` | A request with it is not sent, a call that would send it out does not run, and any other text with it is withheld as a whole |

`where` names the places. Without it a rule holds in all four:

| Place | What it covers |
| --- | --- |
| `model` | Every request to a model provider: the conversation, summaries, and what the reviewer sees. Also what an [external agent](external-agents.md) gets from Stewpot |
| `stored` | The session's log, what clients see, and with it what the model reads later. It includes `model` |
| `telemetry` | What goes to [telemetry](telemetry.md), which is taken from the log |
| `outside` | What a call gives to MCP servers, tools of clients, and other tools with network access, and what is sent to [remote agents](external-agents.md) |

Your own patterns are hidden unless they say otherwise. They use the
[syntax of Rust's `regex`](https://docs.rs/regex/latest/regex/#syntax) and have up to 4,096 characters. They are looked for in each
line by itself. Words are found in upper and lower case.

## Who decides

| Whose | What it can do |
| --- | --- |
| The administrator, in `[masking]` of `/etc/stewpot/config.toml` | Sets the least for each form and place. Patterns there cannot be taken out |
| You | Replace the defaults, also with something looser, down to what the administrator set |
| A project you trust | Only make it stricter |
| A client (`masking` in `session/create`, `--mask`) | Hide more. Anything looser than `hide` everywhere needs the scope `change_mode` |

A session that loads no settings, as with SDKs, still hides credentials and follows the administrator. With a mistake in your file
or the administrator's, no session starts. In a project it is skipped, and the session says so.

## Your own words

What you type is treated the same. A password you paste is hidden before it is stored, so the agent cannot use it either. Put it in
a file or a variable and tell the agent where it is, or store it as a [credential](credentials.md).

## Values are put back in one case only

Stewpot keeps no list of values. A stand-in is made from the value and a random key in `~/.stewpot/masking.key`, so nobody can work
out the value from the stand-in without that key. The key is the same for all sessions on this computer, so somebody who reads
several logs can see that the same person appears in them.

The value goes back only when `core.edit` changes the file that the value is in, on a line that stays as it was. The agent can move,
indent or remove such a line and change everything around it.

| Where the agent uses a mark | What happens |
| --- | --- |
| On a line with a hidden value that it also changes | The edit is refused, because `url = "https://elsewhere/[stand-in …]"` would carry the value to another place |
| In a new file, or in another file than the one with the value | The edit is refused, so a mark is never written in place of a value |
| In a command | The command does not run |
| To MCP servers, tools of clients, scripts of code mode | They get the mark as text |

> **Caution:** An agent that can run commands can use a value without seeing it, for example
> `curl -H "Authorization: Bearer $TOKEN"`, within what the sandbox and the rules allow.

An agent that guesses a value can write it to a file, read it back and compare the stand-ins. Use `hide` for what can be guessed,
such as a phone number.

## Limits

### What is found and what is not

These are examples of ways to write a value. Each was tried with `stewpot masking try`, with a rule for every kind:

| Found | Not found |
| --- | --- |
| `DB_PASSWORD=q8!pLm2zR`, `password: q8!pLm2zR`, `My password is: q8!pLm2zR` | A password without a name: `use q8!pLm2zR to log in`, `sshpass -p q8!pLm2zR`, `curl -u app:q8!pLm2zR` |
| `--password=q8!pLm2zR`, `Password=q8!pLm2zR;` in a connection string | `machine h login app password q8!pLm2zR`, as in a `.netrc` file |
| `"accessToken": "…"`, `X-Api-Key: …`, `aws_secret_access_key = …` with random values | A short password, one of words only, or one with spaces: `password: hunter2`, `password=correct-horse-battery` |
| `Authorization: Bearer …`, `redis://:…@cache:6379/0` | A value backwards |
| `+1 415 555 0132`, `415-555-0199`, `Tel. +49 30 901820` | A phone number without a country: `Tel. 030 901820` |
| `4111-1111-1111-1111`, `DE89 3704 0044 0532 0130 00`, `SSN 536-90-4399` | `SSN 536904399`, `SIN 123456782`, account numbers other than IBANs |
| `Ann Miller <ann.miller@corp-mail.org>` | `ann.miller (at) corp-mail.org`, names, street addresses and dates of birth |

A value that is split over several fields is not found. One layer of base64 is looked into. A value of a known form with `example`, `your` or a long run of one character in it is left
alone, because that is how examples look: `AKIAIOSFODNN7EXAMPLE` is not found.

Things that are not sensitive can be found too. A random value under a name such as `NextToken`, which only marks the next page of an
answer, is taken for a token, and figures such as
`415.555.0132` for a phone number. Hashes, UUIDs and long numbers without groups are left alone. How often this happens in your files is
not known; try one with `stewpot masking try --file FILE`.

### What is not looked at

- **Files.** Masking changes what is read out of them, not the files. Copies kept for [rewind](rewind.md) and
  [own copies](copies.md) hold files as they were. They are in Stewpot's own folders, which only you can read and tools cannot open.
- **What a command does.** It works with the real values. Only its output is masked.
- **Hooks** on this computer get a call as the agent made it.
- **What an external agent does by itself.** It reads files as they are and may send them where it can reach.
- **Pictures** that you [attach](attachments.md), and other files that are not text. The text of a PDF is looked at.
- **Descriptions of tools** that an MCP server gives.
- **Sessions from before you set a rule.** Their logs stay as they are, and clients see what is in them. What is sent to a model from
  them is masked.

When you are asked about an edit, the comparison is masked too. A memory is masked before it is saved, and an artifact with hidden
values is not saved. Subagents, schedules, background tasks, code mode and [replays](replay.md) follow the same rules. Rules given to
one session with `--mask` pass to its subagents, and not to a schedule it makes.

## If something goes wrong

| Message | Cause | Action |
| --- | --- | --- |
| `Not sent: it holds sensitive information (…), and a masking rule refuses that. Take it out first.` | Your request holds a value whose rule is `refuse` | Take the value out |
| `Refused by masking: what the call would send out cannot go there, because …` | A call would give such a value to a server | Tell the agent to do it without the value |
| `Not run: the command holds a mark or a stand-in for a hidden value. …` | The agent copied a mark into a command | Tell it which file or variable holds the value |
| `Not written: the new text holds a mark for a hidden value, …` | The agent copied a mark into another file | Do this step yourself |
| `[Withheld by Stewpot: …]` in place of a result | The result holds a value whose rule is `refuse` | Nothing, or use `hide` |
| `masking knows no kind "…"; there are …` | A name in `[masking.kinds]` is wrong | Use a name from the list in the message |
