# Artifacts

Agents keep finished work, such as a page, report or image, as artifacts with versions (the `core.artifact` tool). Other
agents in the workspace use them by ID.

```sh
stewpot artifacts list
stewpot artifacts get art_…                   # copy it to a file
stewpot artifacts publish art_… --public      # without --public: only people with the link
stewpot artifacts unpublish art_…             # offline at once; the old link never works again
stewpot service --artifacts 0.0.0.0:7400 --artifacts-url https://pages.example.com
```

Only you can publish. Visitors see the version you published until you publish another one, whatever agents save later.
Pages are shown in the browser's sandbox: scripts run, but without cookies, storage or network, so a page has to contain
everything it needs. Put the address behind a proxy with HTTPS, on another host name than the API.
