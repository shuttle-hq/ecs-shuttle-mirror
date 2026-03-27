# Developing

## Prerequisites

### The *Literal* Bare Minimum

<details>
  <summary>Expand</summary>

- a working [`docker`](https://docs.docker.com/engine/install/) installation
- [`docker-compose`](https://github.com/docker/compose/releases) v2.30.0 or newer

</details>

### Recommended

<details>
  <summary>Expand</summary>

[The bare minimum](#the-literal-bare-minimum) plus:

- [`rust`](https://rustup.rs) v1.84 or newer
  - with curl installed: `curl -fsSL https://sh.rustup.rs | sh -s -- -y --default-toolchain 1.84`
- [`cargo-make`](https://github.com/sagiegurari/cargo-make) v0.37.0 or newer
  - with rust installed: `cargo install --force cargo-make`
- [`terraform`](https://developer.hashicorp.com/terraform/tutorials/aws-get-started/install-cli) v1.9.0 or newer
  - select the correct OS for your local environment and follow the provided instructions
- [`aws-cli`](https://docs.aws.amazon.com/cli/latest/userguide/getting-started-install.html) v0.37.0 or newer
  - select the correct OS for your local environment and follow the provided instructions
- [`gh (the GitHub CLI)`](https://github.com/cli/cli#installation) v2.50.0 or newer
  - find the matching section for the OS of your local environment and follow the provided instructions

</details>

### Alternative

<details>
  <summary>Expand</summary>

If you prefer, the `ecs-shuttle` repo includes a `DevContainer` [configuration](../.devcontainer/devcontainer.json)
that provides a containerized, "ready to go" development environment suitable for
working on Shuttle repos. To use it, you *will* still need a working docker installation,
as well as your choice of:

- the [`DevContainers CLI`](https://github.com/devcontainers/cli?tab=readme-ov-file#dev-container-cli)
- the [`DevContainers`](https://containers.dev/) plugin for your IDE of choice
  - [VSCode](https://marketplace.visualstudio.com/items?itemName=ms-vscode-remote.remote-containers)
  - [JetBrains IDEs](https://plugins.jetbrains.com/plugin/21962-dev-containers) (including RustRover)

</details>

## Environment Setup

> [!WARNING]
> Remember kids, we don't commit secrets to the repo **ever**, no matter *how* innocuous they might seem.
> Like [Gandalf says](https://i.imgflip.com/4k23hw.jpg), "keep it secret, keep it safe".

<details>
  <summary>Expand</summary>

The repo's compose file(s) expect a few environment variables to have non-empty values, as
they are passed to the relevant containers on startup. Specifically, the following keys must
have appropriate values:

- `STRIPE_API_KEY`
  - an appropriate value can be found on [this](https://docs.stripe.com/keys#obtain-api-keys) page
- `LOCALSTACK_AUTH_TOKEN`
  - instructions on how to retrieve your LocalStack auth token are
    available [here](https://docs.localstack.cloud/getting-started/auth-token/)
  - **note:** you *will* need a LocalStack account with a pro subscription, which Shuttle
    should provide at some point in your onboarding when you joined the team. If you *weren't*
    issued one, reach out to someone on the engineering team and they should be able to get
    you sorted out, or at least point you in the right direction.
- `AUTH0_CREDS_ID` | `AUTH0_CREDS_SECRET` | `SENDGRID_API_TOKEN`
  - these are sourced from a `.env` file.
  - it's recommended to set these to dummy values unless you want to send
    *real* emails through SendGrid.
  - if you are testing Control's mail functionality, the correct values for a
    local environment can be fetched from [AWS secret
    manager](https://111122223333-4gl2ar46.eu-west-2.console.aws.amazon.com/secretsmanager/listsecrets?region=eu-west-2)
    in the DEV environment.

There are a few ways you can set the correct values where compose will pick them up correctly:

1) *[least convenient]* include them on the command line every time you start your local environment:

    ```bash
    STRIPE_API_KEY='NOT_TODAY_SATAN' LOCALSTACK_AUTH_TOKEN='NO_SECRETS_HERE_BOSS' docker compose up ...
    ```

2) *[convenient, but not ideal]* set them directly in your shell's rc file:

    ```bash
    cat <<EOF >> ~/.bashrc  # or ~/.zshrc for macOS
    STRIPE_API_KEY=SECRET_LEAKERS
    LOCALSTACK_AUTH_TOKEN=GET_BROKEN_FINGERS
    EOF
    ```

3) *[recommended]* set them in one of the `.env` files compose pulls in:

```bash
# in the root of your local `ecs-shuttle` repo
cat <<EOF >> .env
STRIPE_API_KEY=DO_WHAT_YOU_MUST_I_WILL
LOCALSTACK_AUTH_TOKEN=NEVER_LEAK_SECRETS
EOF
```

The repo's compose files are set up to pull environment variables in a waterfall fashion such that
values defined in a compose file take precedence over values environment variables, which take precedence
over values in `.env` files. So, for example, if you created a `.env` file with something like
`LOCALSTACK_AUTH_TOKEN=env-auth-token`, **and** you've set an auth token value in your shell's rc file
like `LOCALSTACK_AUTH_TOKEN=shell-rc-auth-token`, **and** you've just absolutely lost all reason and
have decided to specify a completely different key when you spin up your local environment like
`LOCALSTACK_AUTH_TOKEN="i-have-lost-all-reason-and-cannot-be-stopped" docker compose up -d` then
the value that the localstack container would actually *see* when it came up would be:
`i-have-lost-all-reason-and-cannot-be-stopped`.

The ultimate takeaway here is "though you have options, pick *one* and move on with your day, if you're
undecided, just whack it into a `.env` file and call it good".

The reason that it's mentioned here at all is because *if* you're using `.env` files, the compose files
will honor which ever one is *closest* to the compose file itself in the file system. For example,
if you (for some inexplicable reason) want to run `otel-collector`, `control`, and `proxy` with three
different values for `SHUTTLE_ENV` you could do:

```bash
# in the root of your local `ecs-shuttle` repo
echo 'SHUTTLE_ENV=elysium' >> .env
echo 'SHUTTLE_ENV=mechanus' >> control/.env
echo 'SHUTTLE_ENV=the-abyss' >> proxy/.env
```

And when you spun up your local environment, `otel-collector` will start with a `SHUTTLE_ENV` value
of `elysium`, `control` with a value of `mechanus`, and `proxy` with a value of `the-abyss`. If you
were to then *remove* the two `SHUTTLE_ENV` entries in `control/.env` and `proxy/.env` but *leave*
the entry in the top-level `.env` file, all three services would come up with a `SHUTTLE_ENV` value
of `elysium`.

</details>

## Starting The Local Dev Environment

<details>
  <summary>Expand</summary>

There are two options for how you want the local dev environment brought up:

1) just bring it up, a.k.a "I'll handle reloading if I need to"
    - `docker compose up -d --build`

2) with "hot" reloading enabled, a.k.a "I need to see my changes
   reflected in the running services, compile-time overhead be damned"
    - `docker compose watch`

</details>

## Local Debugging

This document describes the steps needed to debug the `ecs-shuttle` set of
services using the existing docker or docker-compose configuration provided in
that repository.

### Preamble

The Rust debugging ecosystem is evolving, so this document describes the
situation currently. RustRover is the JetBrains solution with a feature-rich
debugger, but it currently cannot connect to a remote gdb server (so this
precludes our Docker Compose configuration). The solution described here uses
CodeLLDB with VsCode, which is normally used to debug compiled C/C++ binaries.

Useful links:

- https://github.com/vadimcn/codelldb/blob/master/MANUAL.md
- https://lldb.llvm.org/use/remote.html
- https://lldb.llvm.org/man/lldb-server.html

### Installation

There are several components you will need on the host and the target docker
container:

On the host:

- An IDE compatible with
  [lldb-server](https://lldb.llvm.org/man/lldb-server.html) (So VsCode, with
  the CodeLLDB plugin installed, although there are others).
- Optional: `lldb` to check a connection manually or debug a problem.
- Optional: https://github.com/cmrschwarz/rust-prettifier-for-lldb a small
  script to pretty print rust container types in the lldb frontend. You’ll want
  to copy the provided `rust_prettifier_for_lldb.py` into the workspace of
  `ecs-shuttle/.vscode`

In the docker container:

- `lldb-server` : use `apt-get install lldb` in the `Dockerfile` or once you
  `exec` into the container.

### Docker

The configuration in the docker-compose configuration needs some adjustment:

```yaml
    security_opt:
      - seccomp:unconfined
    privileged: true
    ports:
      - "1234:1234"
      - "31200-31300:31200-31300"
```

- Open port between the host and the container to facilitate communication
  between the `lldb-server` and the `lldb` client (`1234`)
- Range of ports between the host and container for the `gdb` attach
  client/server communication (`31200-31300`)
- `privileged` and `seccomp:unconfined` to unlock sufficient privileges inside
  the container.

**To start debugging**

Use `docker-compose up -d --build` to start the stack, exec into the target
container, and invoke `lldb-server`

```bash
lldb-server platform --listen "*:1234" --server --min-gdbserver-port 31200 --max-gdbserver-port 31300
```

### VsCode

You’ll need to install the CodeLLDB extension and create a launch
configuration:

```json
{
            "type": "lldb",
            "request": "custom",
            "name": "Remote launch attach",
            "sourceMap": { "/build/": "${workspaceFolder}" },
            "initCommands": [
                "command script import ${workspaceFolder}/.vscode/rust_prettifier_for_lldb.py",
                "platform select remote-linux",
                "platform connect connect://localhost:1234",
                "log enable gdb-remote default",
                "attach 1"
            ],
}
```

You can now add breakpoints and launch a debug session.

### Control Database

Should be reachable with

```sh
psql postgres://shuttle:shuttle@localhost:4515/control-rds
```

## API Contract testing

We use [Schemathesis](https://schemathesis.readthedocs.io/en/stable/faq.html)
to run API contract tests. In order to run these locally, you'll need to bring
up the docker-compose stack and run Schemathesis against the API.

```sh
docker compose up -d --build # just up
docker compose run --rm test-openapi
```

Schemathesis works with the OpenAPI specification generated by the API,
generates both random input data and data provided by the OpenApi examples, and
asserts on status code responses.

In order to generate an OpenAPI endpoint, add an `#[utoipa::path]` attribute
macro to the API endpoint and `ApiDoc` struct in
[`api/mod.rs`](../control/src/api/mod.rs). More details on
[Utoipa](https://github.com/juhaku/utoipa) can be found:

- The GitHub [examples](https://github.com/juhaku/utoipa/tree/master/examples)
- The Utoipa [IntoResponses trait](https://docs.rs/utoipa/latest/utoipa/derive.IntoResponses.html)

After bringing up the Control service using Docker Compose, you can query the
OpenAPI document using the URL:

```sh
curl http://localhost:8001/openapi.json | jq
```

When using Schemathesis, you will need to pay attention to input parameter
and body payload examples, and exhaustive output status codes.
