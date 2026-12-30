# Artifacts

An artifact is finished work of an agent, such as a page, a report or an image, that Stewpot keeps with its versions.

**Applies to:** the terminal and the web app. To publish, the [service](install.md#let-the-service-start-by-itself) has to run.

An agent saves an artifact with the tool `core.artifact`, when you ask for one. Other agents in the same project can read it by its ID. Only you can publish it.

## Get an artifact

1. List what the agents made.

   ```sh
   stewpot artifacts list
   ```

   ```text
   art_01a2c38790b3713d84597d27dd53d3a0  Report
       report.html, version 1, 2026-12-29
   ```

2. Copy one to a file. Without `--out` it gets its own name in the current folder.

   ```sh
   stewpot artifacts get art_01a2c38790b3713d84597d27dd53d3a0 --out report.html
   ```

`--at VERSION` takes an earlier version. `--force` replaces a file that exists.

## Publish one

> **Warning: exposure of secrets.** Whoever has the link can see a published artifact, without a sign-in. Read it before you publish it.

1. Start the service with an address for artifacts.

   ```sh
   stewpot service --artifacts 127.0.0.1:7400 --artifacts-url https://pages.example.com
   ```

2. Put the address behind a proxy with HTTPS. It must be another host name than that of the web app: the service refuses to start with the same one.
3. Publish a version. `--public` also lists it on the front page of the address.

   ```sh
   stewpot artifacts publish art_01a2c38790b3713d84597d27dd53d3a0
   ```

   ```text
   version 1 is published: https://pages.example.com/a/5c0a6e1ff37c454f8ff0651fe9af964cc46e8f3d56d1e134
   ```

4. Take it offline. Stewpot asks first. The link then answers with `404`, and never works again.

   ```sh
   stewpot artifacts unpublish art_01a2c38790b3713d84597d27dd53d3a0
   ```

Visitors see the version that you published, whatever agents save later. Publishing again keeps the link and shows the latest version.

> **Warning: loss of data.** `stewpot artifacts delete ID` deletes all versions for good. It asks first. Where nobody can answer, such as in a script, it changes nothing unless you add `--yes`. The same holds for `unpublish`.

## Limits

- Pages run in the browser's sandbox: scripts run, but without cookies, storage or network. A page has to contain everything that it needs.
- An artifact has at most 8 MiB.
- When `--artifacts` names an address of this computer only, the list of public pages is shown only under the host of `--artifacts-url`.
- Stewpot keeps at most 50 versions of an artifact and 2,000 artifacts.

## If something goes wrong

| Message | Cause | Do this |
| --- | --- | --- |
| `Start … to make it reachable` | The service does not run with `--artifacts` | Start it so |
| `use --force to replace it, or --out for another name` | The file exists | Choose one of the two |
