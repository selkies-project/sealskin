# Working on this repository

SealSkin is developed beside [selkies](https://github.com/selkies-project/selkies), which streams the
desktops it orchestrates, and follows the same working conventions; this file holds them and the
cross-cutting rules no single module reveals. Mechanism lives in the docstring of the module that
implements it and in the [development page](docs/content/development.md), never here.

## Layout

`VERSION` at the root is the one version of the server, the served UI, the browser extension, and
the mobile shells. `server/` is the FastAPI application with its tests, Caddy template, and wheel
packaging; `crates/sealskin` its Rust port, the `sealskin` binary, held to the same parity scenarios
and built in the Cargo workspace at the root, beside `crates/yaml`, the YAML both read and write,
and `crates/policy-catalog`, the tool that writes the browser policy catalogs; `client/` the UI (`client/src`), the esbuild pipeline that also
packages the extension and mobile shells (`client/build.ts`), and their tests, TypeScript throughout;
`tests/parity/` the recorded
scenarios a server is held to over its sockets, and their runner; `browser_extension/` the manifests and zip script; `mobile/` the
Capacitor project; `kubernetes/` the manifest that installs the server in a namespace; `docs/` the Fumadocs site over the pages under `docs/content`; `release-notes/`
one Markdown file per stable release. `docs/AGENTS.md` is the block `next dev` writes for the site's
own Next.js version, not a copy of this file.

Dependencies follow one rule in every language and form the project takes them in (a crate, an npm
or PyPI package, a conda or system library, a GitHub Action, a container image): the candidates for
a capability are compared with each other by usage (downloads and dependents in their own ecosystem)
and by maintenance (how recent and how steady their releases and commits are), and the one that
leads on the two together is taken. One that trails the alternatives on either, or is archived or
deprecated, is not taken even where it would fit, and the change that adds a dependency gives the
comparison. One dependency serves each capability: where the tree already depends on one for
something, a second one for the same thing is not added beside it. Where no candidate fits the
tree's other constraints (its licenses, the dependencies it already has) or every one is abandoned,
the capability is written here, on dependencies that do.

## Comments and documentation

Google-style docstrings on every module, class, and public function, with the types on the
signature; Ruff enforces the `D` rules with the Google convention. The Server Reference is rendered
from those docstrings as Markdown, so a docblock describes the tree as it is now, names no issue or
task number, narrates no past revision, and keeps anything shaped like `<name>` inside backticks.
Comments are terse and say why a line is the way it is, never what it does or what it replaced.
Everything is written in American English. The prose under `docs/content` follows the same rule.

TypeScript (`client/`, `tests/parity`) follows Selkies' conventions: a `/** ... @module */`
docblock on every module, JSDoc with `@param name description`, `@returns`, and `@throws` and no
types in the tags, since the signature is the type; no `any`, where a value of unknown shape is
`unknown` and narrowed where it arrives (`client/src/lib/narrow.ts`); no `as` that narrows, and
where no check can show a type, a named function in one place that says so and why; a global the
typings do not carry declared in a `.d.ts`; and erasable syntax only, so Node runs the sources as
they are. ESLint refuses the rest and takes no inline configuration.

## Invariants

- Settings are declared once, in `SETTING_DEFINITIONS`; a new setting is an entry there and a
  regenerated `docs/content/settings.md` (`npm run generate:settings` in `docs/`), which CI checks.
- The browser policy catalogs under `server/app/browser_policy_catalog` are written by
  `cargo run -p policy-catalog` (`crates/policy-catalog`) from the engines' definitions at the
  revisions it pins, never by hand; their translations are fetched by the same tool with
  `--translations` when the server is packaged and are not committed.
- All backend access goes through the provider `get_provider` returns (Docker's also through
  `docker_utils`), all YAML through `persistence`, and every launch through `build_launch_spec`.
- What the nodes of a cluster share is an object of `store.MOUNTS`, read and written through
  `persistence` so that it works the same in a file, a bucket, or another node's files; the store
  holds no secret, and whatever a node alone needs stays under `node_state_path`.
- A node calls another only through `cluster.call`, and a user's request reaches the node it
  concerns through the dependencies in `routing`; sessions, their credentials, and home
  directories stay with the node that holds them.
- Every route takes a credential through its dependencies (`verify_token` and the role checks built
  on it, `through_proxy`, `peer`, `streaming_peer`), or is listed in `PUBLIC` in
  `server/tests/test_route_guards.py` with the reason anyone may call it and a test that its handler
  refuses what it must; a route the proxy or the nodes alone call sits under a prefix `Caddyfile.tpl`
  refuses to clients. That test fails on a route that is neither, so the check is made where the route
  is added, not remembered later.
- The web sign-in is a cookie on the web app's origin, so a session of a web sign-in is never
  served on that origin, and every route it authenticates checks `security.same_origin`.
- The collaboration and token tables (`server/app/collaboration.py`) drive Selkies' secure mode as
  its documentation describes it, and are a reference implementation of it: a change there is
  measured against a Selkies session, not reasoned about.
- `VERSION` is read by the client build, the packaging scripts, `server/app/version.py`, and the
  wheel build; a release tag is that version exactly, with no leading `v`, on a commit of `main`,
  with `release-notes/<version>.md` present, or the release workflow refuses it. A release is cut
  by running that workflow from the Actions tab, which tags the commit it started from, or by
  pushing the tag; a tag that already exists has to be on the run's commit.

## Testing

Run what CI runs before reporting a change: `ruff check server` and `pytest server/tests`, `cargo fmt
--check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test` for the Rust server, the
client build, its tests, and the checks of its TypeScript (`npm ci && npm run build && npm test &&
npm run typecheck && npm run lint` in `client/`, after `npm ci` in `client/test/browserstack/` for
the driver's types), the parity harness (`npm run parity` there, on
Node 26, and `npm run parity:rust` for the Rust server), the version consistency check, and `python3 docs/scripts/generate-settings-doc.py --check` for the docs. A
change to a path the benchmarks in `server/benchmarks` cover (`codspeed.yml`) runs them too:
`pytest server/benchmarks`, with `--codspeed` once `pytest-codspeed` is installed. A change to the
served UI or a shell is tried in the extension or app it ships in, not only in the build; a change to a session
is tried against a running Selkies container, which the development page shows how to start.
`client/test/e2ee.test.ts` also runs in real browsers (`browserstack.yml`, `client/test/browserstack/`):
keep it to the Node APIs that directory's shims cover (`node:test`, `node:assert/strict`, `node:fs`).
A change to what a route answers records the scenarios that drive it again (`npm run parity:record`),
and a new route is driven by a scenario or named in `tests/parity/undriven.json` with the reason it
cannot be. Validate in a sandbox, never in a session someone is using.

## Threat model

`docs/threat-model.md` states what SealSkin does, its principals from an anonymous client up to an
admin, its entry points, what matters most, how to exercise it, and how severity is rated. The
threat model is the rule the code is held to, not a
description of it: where the code lets a principal reach what the model keeps from it, the code is
the defect even when `docs/` and a test agree with it, and the fix corrects all three. Anyone, an
agent included, may change the rule to harden it (a principal reaching less, a boundary it did not
state yet); loosening it is a maintainer's call. Keep the model current in the commit that moves
it: a new route, socket, proxy hop, or stored secret joins its entry points, a new role or
credential its principals, and a change to what a role may reach its rules.

CodeQL's code scanning and the other checkers (ruff with its docstring rules; Dependabot's alerts;
Snyk Code's findings, `snyk.yml`) are at least stylistic recommendations: a finding is fixed in the code
and its alert closed by the next scan or update, never dismissed or closed by hand, and a lint is
not silenced (`noqa`, `eslint-disable`) where the code can be written its way. Code that is safe
through a check a checker cannot follow (a validator in another function, a lookup in a table the
code fills itself) is rewritten so the check sits where it is recognized (CodeQL's
`*Customizations.qll` in github/codeql lists the forms: for a Python path, `os.path.realpath` and
then `startswith` on that result; for a value from a fixed set, `==` or `in` against literals; for
a redirect, a constant prefix the value follows), so the checker keeps watching that path. A
protocol requirement alone is dismissed, with the standard that fixes it named (a hash, port or
file format the protocol or its tools prescribe).

## Landing a change

One commit per concern under a one-line `type: Sentence` subject, the contributor's own identity
on it, no generated bundles, and the suites run named in the pull request. Pushes to `main` alone
publish anything: the pre-release, the site, the mobile store uploads, and the release; every other
ref builds self-contained. An issue is closed by a maintainer, never by you.
