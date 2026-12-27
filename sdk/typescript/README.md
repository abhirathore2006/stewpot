# @stewpot/sdk

TypeScript and JavaScript SDK for [Stewpot](https://github.com/abhirathore2006/stewpot), an agent harness that runs every
command of an agent in a sandbox.

```ts
import { Stewpot } from "@stewpot/sdk";

const client = await Stewpot.spawn();
const session = await client.session.create({ workspace: process.cwd(), mode: "manual" });
session.onApproval((req) => (req.tool === "core.read" ? "allow_once" : "reject"));
const result = await session.run("What does the README say?");
console.log(result.text);
```

It starts the `stewpot` program, which has to be [installed](https://abhirathore2006.github.io/stewpot/install.html), or
connects to one on another computer. [Everything the SDKs do](https://abhirathore2006.github.io/stewpot/sdks.html).

Pre-release: the protocol is `0.1` and will change. Use an SDK and a program of the same version.
