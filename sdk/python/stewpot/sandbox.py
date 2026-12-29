"""For a program of yours that confines the commands of agents (SDK-8)."""

import json
import os
from typing import Mapping, Optional

from ._generated import SandboxRequest


def sandbox_request(environ: Optional[Mapping[str, str]] = None) -> SandboxRequest:
    """What Stewpot asks a sandbox program to run, and what that may touch.

    The program runs ``command`` in ``cwd`` with ``env`` as all of its environment, so that it can do no more, and
    ends as the command does.
    """
    text = (os.environ if environ is None else environ).get("STEWPOT_SANDBOX_REQUEST")
    if text is None:
        raise RuntimeError("STEWPOT_SANDBOX_REQUEST is not set: Stewpot starts this program")
    request: SandboxRequest = json.loads(text)
    # What a newer one leaves out or adds could matter.
    if request.get("version") != 1:
        raise RuntimeError(f"this SDK knows version 1 of a sandbox request, not {request.get('version')}")
    return request
