# Running Stewpot on a server

One container runs `stewpot service` with the web app. There is no published image: it is built from this repository.
You need Docker 24 or newer with Compose, about 2 GB of memory for the build, and a few minutes.

## First run

```sh
git clone … stewpot && cd stewpot

docker compose -f docker/compose.yaml up --build -d --wait
docker compose -f docker/compose.yaml exec stewpot stewpot web login       # a link that signs one browser in
docker compose -f docker/compose.yaml exec stewpot stewpot login anthropic # paste the key; it is not shown
docker compose -f docker/compose.yaml restart                              # the service reads keys when it starts
```

On **Ubuntu 24.04 and Debian 13**, load the AppArmor profile first and add its file to every command:

```sh
sudo cp docker/apparmor-stewpot /etc/apparmor.d/stewpot && sudo apparmor_parser -r /etc/apparmor.d/stewpot
docker compose -f docker/compose.yaml -f docker/compose.apparmor.yaml up --build -d --wait
```

**The model key.** `stewpot login anthropic` or `stewpot login openai` stores it in the data volume, in a file agents
cannot read. It is then in no image, Compose file, environment or `docker inspect` output. For a service that works like
OpenAI's, add `--base-url https://openrouter.ai/api/v1`. To choose the model, set `STEWPOT_MODEL`, such as
`openai/gpt-5`, in the shell or in `docker/.env`. `stewpot login chatgpt` does not work inside a container yet: its sign-in
page returns to a port on the same computer.

**Your projects** are in the `work` volume, at `/work`. To use a folder of the server instead, replace `work:/work` in the
Compose file. It has to be writable for user ID 1000. The image has git and curl; for other tools, build your own image
`FROM stewpot:local` and switch back to `USER stewpot` at the end.

**From other devices.** The app is published to the server itself only (`127.0.0.1:7343`). Either forward the port,
`ssh -L 7343:127.0.0.1:7343 server`, or put a proxy with HTTPS in front and set
`STEWPOT_WEB_URL=https://pot.example.com`. The proxy has to pass on the Host header and WebSockets.
Only with HTTPS can a phone get [notifications while the app is closed](notifications.md#on-a-phone-or-with-the-app-closed). For those the
service has to reach the browsers' push services on the internet, on port 443.

**Upgrade:** `git pull`, make a backup, then `up --build -d --wait` again. Running turns get 20 seconds to finish their step;
the new container goes on with them.

## The sandbox in a container

Commands of agents run in a sandbox of their own inside the container: they can write only to the project and their
scratchpad, have no network unless you allow a host, and see neither the service nor its data. Docker's default options
do not allow building one. Tested on Docker 24 (Linux 5.15) and in CI on Ubuntu 24.04:

| Options | Sandbox |
| --- | --- |
| Docker's defaults | refused: no user namespaces |
| `seccomp=docker/seccomp.json` only | refused: no `/proc` of its own |
| `systempaths=unconfined` only | refused: no user namespaces |
| both, as in `docker/compose.yaml` | works, also with no capabilities, no new privileges and a read-only system |
| both, on Ubuntu 24.04 without the AppArmor profile | refused: AppArmor |
| both, on Ubuntu 24.04 with `apparmor=stewpot` | works |

What they loosen:

- `docker/seccomp.json` is Docker's own system call filter (from moby/profiles, Apache-2.0) and allows six more calls:
  `clone`, `unshare`, `setns`, `mount`, `umount2` and `pivot_root`. More of the kernel can be reached this way, which is why
  hosts restrict it. In exchange each command is confined far more tightly than the container is.
- `systempaths=unconfined` shows paths in `/proc` that Docker hides. The kernel only allows a sandbox its own `/proc` when
  nothing is hidden in the outer one. The service is not root and has no capabilities, so it cannot use the dangerous ones.

**When the host does not allow it, Stewpot does not start**, and says what the system answered. Some hosted container
platforms do not let you set these options; use a virtual machine there. Do not use `--privileged`: it takes away the
container's own protection. `STEWPOT_REQUIRE_SANDBOX=0` runs without a sandbox, with a warning at every start. Then a
command can read everything the service can, your model key included.

Not tested: Podman, rootless Docker, and hosts with SELinux.

## State in a database

The `data` volume is enough for one server. To keep sessions in Postgres, and artifacts in an S3-compatible service, see
[Store data in Postgres or S3](storage.md). In the container:

```sh
dc exec stewpot sh -c 'umask 077; cat > /data/auth/postgres-password'    # paste the password, then Ctrl-D
# add [storage.postgres], with password_file = "/data/auth/postgres-password", to /data/config.toml
dc stop && dc run --rm stewpot storage move --state postgres && dc up -d --wait
```

A database in another container is another host for Stewpot, so it needs a certificate; `ca_file` names a private authority.
Keep the `data` volume: sign-ins, keys, memory and settings stay in it.
