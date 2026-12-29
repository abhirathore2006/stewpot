# Connect a model

Stewpot sends the requests of agents to a model provider that you choose. It needs a key or a sign-in for one.

| Provider | What you need | Names of models |
| --- | --- | --- |
| Anthropic | An API key | `anthropic/<model>` |
| OpenAI | An API key | `openai/<model>` |
| A service or local server with the API of OpenAI (Chat Completions) | Its address, and a key if it asks for one | `openai/<model>` |
| ChatGPT plan | A sign-in with a browser | `chatgpt/<model>` |

[Plugins](write-plugins.md#models) can add providers. A Claude plan (Pro or Max) cannot be used: use an API key. Stewpot does not read the sign-ins of
Claude Code or Codex.

> **Caution: cost.** The provider bills the requests of your agents. Set [a limit for each session](limits.md#limits-for-a-session) before you let agents work alone.

## Store an API key

1. Start the command for your provider.

   ```sh
   stewpot login anthropic        # or: stewpot login openai
   ```

2. Paste the key and press Enter. The key is not shown. Stewpot answers:

   ```text
   Key stored. Agents cannot read it. A running service uses it after a restart.
   ```

3. Check it.

   ```sh
   stewpot doctor
   ```

   The line `providers` names the provider, and `default` the model that is used when you name none.

The key is in `~/.stewpot/auth/model-keys.json`, which only your user can read. Stewpot does not ask the provider whether the key is valid: a wrong one
fails with the first request. `stewpot logout anthropic` deletes the stored key.

### Use a variable instead

`ANTHROPIC_API_KEY` and `OPENAI_API_KEY` work too, and count before a stored key. The [service](install.md#let-the-service-start-by-itself) does not get
them from your shell.

## Use another service or a local model

1. Store the key with the address of the service.

   ```sh
   stewpot login openai --base-url https://openrouter.ai/api/v1
   ```

   The key goes to this address only. For a local server without a key, set the address and no key:

   ```sh
   export OPENAI_BASE_URL=http://localhost:11434/v1
   ```

2. Name a model of that service, because the default does not exist there.

   ```sh
   stewpot run --model openai/llama3.1 "Summarise this project"
   ```

## Use your ChatGPT plan

> **Note:** this sign-in has been tried with a stand-in for the servers of OpenAI, not yet with a real account. OpenAI calls it a
> [preview for open-source and locally hosted apps](https://developers.openai.com/siwc/token-sharing-open-source).

1. Run `stewpot login chatgpt`. Your browser opens. `--no-browser` prints the address instead.
2. Allow Stewpot to use your plan. The command waits up to ten minutes, then prints `You're using your ChatGPT plan.` and the models.

Usage counts towards your plan. See and limit it in the [settings of ChatGPT](https://chatgpt.com/settings/usage). `stewpot logout chatgpt` signs out.

For a server, sign in on your computer, then move `chatgpt.json` from Stewpot's data folder to that of the server over SSH. Do not keep using it in both
places: each renewal replaces the token.

## Choose the model

The first of these that is set counts:

1. `--model` for one session, or `/model` in the terminal interface
2. `model` in `~/.stewpot/config.toml`
3. `STEWPOT_MODEL`, as `provider/model`
4. The default of the first provider that is set up: Anthropic (`claude-opus-5-5`), then OpenAI (the variable `OPENAI_MODEL`, or else `gpt-5`), then your ChatGPT plan

Other settings for models, such as the one that [checks calls in auto mode](auto-mode.md), are in the [settings](settings.md).

## If something goes wrong

| Message | Cause | Action |
| --- | --- | --- |
| `no model configured: set ANTHROPIC_API_KEY (or OPENAI_API_KEY), or pass --model` | No provider is set up | Store a key as above |
| `that is not a key; nothing was changed` | The input was empty or had a space in it | Copy the key again, without spaces |
| `--base-url must be an address such as …` | The address does not start with `https://` or `http://` | Give the whole address |
| `ANTHROPIC_API_KEY is set too, and comes first.` | The variable counts before the stored key | Unset the variable to use the stored key |
