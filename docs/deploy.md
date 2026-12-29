# Server deployment

A server deployment runs Stewpot with its web app in one container, for you to use from other devices.

**Applies to:** Docker 24 or newer with Compose, on Linux. There is no published image: it is built from the source, which takes about 2 GB of memory. Not tested: Podman, rootless Docker, and hosts with SELinux.

> **Warning: loss of protection.** Do not run the container with `--privileged`, and do not set `STEWPOT_REQUIRE_SANDBOX=0`. The first takes the container's protection away. With the second, a command of an agent can read all that the service can, your model key included.

## Before you start

- On **Ubuntu 24.04 and Debian 13**, load the AppArmor profile, and add `-f docker/compose.apparmor.yaml` after `-f docker/compose.yaml` in every command on this page.

  ```sh
  sudo cp docker/apparmor-stewpot /etc/apparmor.d/stewpot
  sudo apparmor_parser -r /etc/apparmor.d/stewpot
  ```

- Decide where your projects are. Without a change they are in the volume `work`, at `/work`. To use a folder of the server, replace `work:/work` in `docker/compose.yaml`. User ID 1000 must be able to write to it.

## Install

1. Get the source.

   ```sh
   git clone https://github.com/abhirathore2006/stewpot
   cd stewpot
   ```

2. Build and start. The command ends when the container is healthy.

   ```sh
   docker compose -f docker/compose.yaml up --build -d --wait
   ```

3. Store the key of your model provider. Paste it when asked; it is not shown.

   ```sh
   docker compose -f docker/compose.yaml exec stewpot stewpot login anthropic
   ```

   Or `stewpot login openai`. For another service that works like OpenAI's, add `--base-url https://openrouter.ai/api/v1`. `stewpot login chatgpt` does not work inside a container.

4. Restart, as the service reads keys when it starts.

   ```sh
   docker compose -f docker/compose.yaml restart
   ```

5. Make a link that signs one browser in, and open it on the same computer.

   ```sh
   docker compose -f docker/compose.yaml exec stewpot stewpot web login
   ```

6. Check the sandbox. The line `Selected backend` says `bubblewrap`.

   ```sh
   docker compose -f docker/compose.yaml exec stewpot stewpot doctor
   ```

The key is in the data volume, in a file that agents cannot read. It is in no image, Compose file or environment.

## Reach it from other devices

The app is open to the server itself only, at `127.0.0.1:7343`. Choose one:

- **Forward the port** from your computer: `ssh -L 7343:127.0.0.1:7343 server`. Then open the link there.
- **Put a proxy with HTTPS in front**, and set `STEWPOT_WEB_URL=https://pot.example.com` in the shell or in `docker/.env`. The proxy has to pass on the Host header and WebSockets.

> **Warning: exposure of secrets.** Do not remove `127.0.0.1` from the ports in `docker/compose.yaml`. The connection behind the proxy is not encrypted.

Only with HTTPS can a phone get [notifications while the app is closed](notifications.md#on-a-phone-or-with-the-app-closed). The service then has to reach the browsers' push services, on port 443.

## Settings of the container

| Variable | Meaning |
| --- | --- |
| `STEWPOT_WEB_URL` | The address that you type into the browser. Without it `http://127.0.0.1:7343` |
| `STEWPOT_MODEL` | The model, such as `openai/gpt-5` |
| `STEWPOT_USER` | The name that sessions belong to. Without it `stewpot`. After restoring a backup, use the name it was made with |

Set them in the shell or in `docker/.env`. Never put a key there. All other settings are in `/data/.stewpot/config.toml`, see [Settings](settings.md).

The image has git and curl. For other tools, build your own image `FROM stewpot:local`, and end it with `USER stewpot`.

## Upgrade

1. Make a [backup](backup.md).
2. Get the new source: `git pull`.
3. Build and start again: `docker compose -f docker/compose.yaml up --build -d --wait`.

Running turns get 20 seconds to finish their step. The new container goes on with them.

## What the options loosen

Each command of an agent runs in a sandbox of its own inside the container. Docker's default options do not allow building one, so `docker/compose.yaml` has two more:

| Options | Sandbox |
| --- | --- |
| Docker's defaults | Refused: no user namespaces |
| `seccomp=docker/seccomp.json` only | Refused: no `/proc` of its own |
| `systempaths=unconfined` only | Refused: no user namespaces |
| Both | Works, also with no capabilities, no new privileges and a read-only system |
| Both, on Ubuntu 24.04 without the AppArmor profile | Refused: AppArmor |
| Both, on Ubuntu 24.04 with `apparmor=stewpot` | Works |

- `docker/seccomp.json` is Docker's own filter of system calls and allows six more: `clone`, `unshare`, `setns`, `mount`, `umount2` and `pivot_root`. So more of the kernel can be reached from the container.
- `systempaths=unconfined` shows paths in `/proc` that Docker hides. The service is not root and has no capabilities, so it cannot use the dangerous ones.

Some hosted container platforms do not let you set these options. Use a virtual machine there.

## Keep the state in a database

The `data` volume is enough for one server. To move sessions to Postgres, and large files to an S3-compatible service, see [Storage](storage.md). In the container:

1. Put the password into a file. Paste it, then press Ctrl+D.

   ```sh
   docker compose -f docker/compose.yaml exec stewpot sh -c 'umask 077; cat > /data/.stewpot/auth/postgres-password'
   ```

2. Add `[storage.postgres]` to `/data/.stewpot/config.toml`, with `password_file = "/data/.stewpot/auth/postgres-password"`.
3. Stop the service, move, and start it.

   ```sh
   docker compose -f docker/compose.yaml stop
   docker compose -f docker/compose.yaml run --rm stewpot storage move --state postgres
   docker compose -f docker/compose.yaml up -d --wait
   ```

A database in another container counts as another host, so it needs a certificate. `ca_file` names a private authority. Keep the `data` volume: sign-ins, keys, memory and settings stay in it.

## If something goes wrong

| Message or sign | Cause | Do this |
| --- | --- | --- |
| `not starting without a sandbox` | The host does not allow the sandbox. The message has what the system answered | On Ubuntu and Debian load the AppArmor profile. Elsewhere use a virtual machine |
| `this is not the address of this service` (403) | The address in the browser is not the one in `STEWPOT_WEB_URL` | Set that to what you type into the browser |
| An agent cannot write to `/work` | The folder belongs to another user | Let user ID 1000 write to it |
