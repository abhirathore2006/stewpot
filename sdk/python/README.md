# stewpot

Python SDK for [Stewpot](https://github.com/abhirathore2006/stewpot), an agent harness that runs every command of an agent
in a sandbox.

```python
from stewpot import Stewpot

async with await Stewpot.spawn() as client:
    session = await client.session.create(workspace=".", mode="manual")
    session.on_approval(lambda req: "allow_once")
    result = await session.run("What does the README say?")
    print(result.text)
```

It starts the `stewpot` program, which has to be [installed](https://abhirathore2006.github.io/stewpot/install.html), or
connects to one on another computer. [Everything the SDKs do](https://abhirathore2006.github.io/stewpot/sdks.html).

Pre-release: the protocol is `0.1` and will change. Use an SDK and a program of the same version.
