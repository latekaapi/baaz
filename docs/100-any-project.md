# 100 — Checks, worktrees and orchestration for any project

Written 21 Dec 2026 by an Opus planning session. **Plan only. Nothing here is built.** Building starts
when the owner approves it, stage by stage (§10). Nothing is pushed without the owner's OK (rule 17).

**Why.** On 21 Dec the owner prepared a Laravel + Playwright project, `acme-10x`, for a Baaz worker run
(Acme M3.5). Workers, goals and orchestration ran only after a hand-made `.baaz/project.toml` and a
26-line `.baaz/setup.sh`. Those two files are the worked example this plan turns into general behaviour. The
owner principle is docs/85-plan.md:183: *Baaz decides*. People never type a check command, and a project
should not need a hand-written setup script before workers can run in it.

**Scope.** Any software project on any person's Mac, not this owner's machine: PHP, Ruby, JVM, .NET,
Elixir, Swift and Deno projects, and repos with more than one language, as well as npm, Cargo, pytest, Go
and make. This plan covers how Baaz finds, runs and times checks, what a worktree is given, what worktrees
share, which commit they are cut from, and a first-add "project doctor" that drafts and tests all of it.

**Citations** are to committed `main` at `944418d8` unless marked otherwise. While this plan was written,
another session had uncommitted changes in this checkout to `crates/baaz-core/src/worktrees.rs`: `resolve_base`
now uses the folder's current branch, and `lend_dependencies` skips folders whose lockfile differs. §6 takes
those changes into account.

---

## 0. The worked example, read

`acme-10x/.baaz/project.toml` (git-excluded, local only):

| key | value, in short | what it says Baaz lacks |
|---|---|---|
| `setup` | `sh "$BAAZ_PROJECT_ROOT/.baaz/setup.sh"` | everything in §0.1 |
| `run` | `… php artisan serve --port=$BAAZ_PORT --no-reload` | nothing (works today) |
| `preview_url` | `http://127.0.0.1:${BAAZ_PORT}/` | nothing |
| `check` | `PATH=/opt/homebrew/opt/php@8.5/bin:/opt/homebrew/opt/node/bin:$PATH sh -c 'node --test … && ./vendor/bin/pest <2 files>'` | detection (§2), a machine-specific PATH (§2.6), a fast tier separate from the full suite (§3), more than one language (§2.4) |

### 0.1 `setup.sh`, line by line

| what it does | general need | section |
|---|---|---|
| prepends `php@8.5`, `node` and `postgresql@18` keg-only bins to PATH | toolchains not on the login PATH | §2.6 |
| `cp .env`, `cp .env.testing` from the root | copy git-ignored config into worktrees (`.worktreeinclude` already does this, but nobody wrote one) | §4 |
| `git update-index --skip-worktree .env.testing`, then edit `DB_DATABASE` in it | a separate test database per worktree, in a **tracked** env file | §5 |
| `createdb acme_tenx_test_w$BAAZ_PORT` if missing | a separate database per worktree, named from a port that is **reused** after a discard | §5.1 |
| `cp bootstrap/cache/trip-*.json circuits-*.json`, `cp public/data/trip-*` | generated, ignored caches the app reads | §4 |
| `ln -s` for `storage/app/media`, `storage/app/uploads`, `public/{media,storage,uploads}` | large ignored folders, linked rather than copied | §4 |
| `npm run build` | built assets the test suite needs (Laravel's "Vite manifest not found") | §4.3, §8 |
| nothing at the end | the per-worktree databases had to be dropped by hand | §5.3 teardown |

The repo is also on `tenx` (401 commits that `main` lacks; the two have diverged), while `origin/HEAD` is
`main`, an old app (§6).

Current `detect()` on this repo returns `Check::Parse`. `package.json` has no `test` script, and nothing else
matches (§1). The repo does document its commands: `composer.json` `scripts.test` (`php artisan test`), CI
`run:` steps in `.github/workflows/ci.yml` (`vendor/bin/pint --test`, `php artisan test`,
`bash scripts/ci-browser.sh`), and `AGENTS.md` lines 50–51 on test databases.

---

## 1. Current behaviour, with citations

**Checks.**
- `detect()` checks, in order: a declared `check`/`test`, a `package.json` `test` script, `Cargo.toml`,
  pytest signs, `go.mod`, and a `Makefile` `test:` target. Otherwise it returns `Check::Parse`
  (`crates/baaz-core/src/checks.rs:48-94`). It returns at the **first** hit, so a repo with two
  languages is checked in only one of them.
- `declared()` reads `.baaz/project.toml` with its own one-line reader, `toml_string`
  (`checks.rs:42-45`, `:111-116`). That reader differs from `parse_project_toml` (`worktrees.rs:790`). It
  strips only `"`, so `check = 'x'` comes back with its quotes. It does not unescape. A `"""` multi-line
  `check` reads as empty and is dropped, so `detect` silently falls through to the conventions. **Two
  readers of one file disagree.**
- `missing_tool()` treats a found check whose first word is not on PATH as Baaz's problem
  (`checks.rs:99-107`). At land, the check then drops to `Parse` (`crates/baaz/src/orchestra/worker_work.rs:412-414`).
- `run()` runs `/bin/sh -c` through `provider::env_path::tool`, with the login PATH
  (`crates/provider-runtime/src/env_path.rs:94`, `:166-171`) and **no other environment**: no
  `BAAZ_PORT`, `BAAZ_PROJECT_ROOT` or `BAAZ_WORKTREE_PATH` (`checks.rs:135-138`).
- Deadlines: 600 s for a task's check and for land (`worker_work.rs:10`, `:414`), 15 min for a goal's check
  (`crates/baaz/src/goals.rs:24`). **A 12-minute suite is killed at land.**
- `environment_cause()` recognises only six signs, all Node, Python or shell (`checks.rs:181-192`).
- Checks of one project run one at a time (`checks.rs:210-218`).
- Agreement: a declared check is shown once per project, and again when it changes
  (`crates/baaz/src/agent_checks.rs:60-94`, `crates/baaz/src/project_run.rs:187-224`). A check found by
  convention runs as it is (`agent_checks.rs:16-17`).

**Where the one check is used.** After every goal turn (`goals.rs:192-194`). For a writer task's verdict,
when the task names no check of its own (`crates/baaz/src/orchestra/reports.rs:128-138`,
`worker_work.rs:205-289`). After each land item, in the lead folder (`crates/baaz-core/src/land.rs:322-325`).

**Worktrees.**
- Base: the remote default branch, fetched, or the local branch of that name when it is ahead
  (`worktrees.rs:240-283` at HEAD). This is being replaced, uncommitted, by "the folder's current branch".
- `.worktreeinclude` copies ignored **files** that match it. It never links, and it never copies a folder
  (`worktrees.rs:606-640`, `source.is_file()` at `:630`).
- `lend_dependencies` clones six named dependency folders (`worktrees.rs:648`, `:683-722`).
- `ProjectConfig` has `setup`, `run` and `preview_url` only (`worktrees.rs:764-773`).
- Env: `BAAZ_WORKTREE_PATH`, `BAAZ_PROJECT_ROOT`, `BAAZ_PORT` and `BAAZ_PORT_COUNT` (`worktrees.rs:118-125`).
  These reach agent sessions (`crates/baaz/src/app/sessions/provider_open.rs:124`) and terminals
  (`crates/baaz/src/terminal/host.rs:387`), **not checks** (above).
- Setup runs once per worktree, in the background (`worktrees.rs:902-936`). It is not run again on restore
  (`:1388`).
- A port block is freed when the row is deleted: on discard (`:1199`), on move-back (`:1478`) and when a
  landed worktree is forgotten (`:552`). **The next worktree gets the same `BAAZ_PORT`**, so a database
  named from it is reused, with stale contents.
- Worktree folders are removed by `discard_unused` (`:1172`, `git worktree remove` without `--force`, which
  refuses untracked files), `remove_folder` (`:1265`, from `archive`, `:1314`) and `move_back` (`:1458`).
  Nothing runs before removal.

**Orchestration.**
- A writer's worktree is cut from the lead's `lead_state` (its HEAD plus a snapshot), never from `origin`
  (`worker_work.rs:118-129`). Workers are on the right code today. Only a session's own worktree is not.
- Setup is **started**, not awaited. The worker opens at the same moment
  (`crates/baaz/src/orchestra/start.rs:594-599`). `run_worktree_setup` is fire-and-forget
  (`crates/baaz/src/app/sessions/worktree.rs:196-210`). When the person has not agreed to the setup, it
  asks in a dialog. **If another dialog is up, setup is skipped with a toast** (`worktree.rs:215-219`).
- `judge` never looks at whether setup ran (`worker_work.rs:205-289`).

---

## 2. Gap 1: check detection

### 2.1 Design: candidates, not one answer

`detect(folder) -> Check` stays for its callers. Underneath, a new `checks::candidates(folder) -> Vec<Candidate>`
returns every command it can find:

```rust
pub struct Candidate {
    pub command: String,
    pub source: Source,      // Declared | Convention(Ecosystem) | Runner(file, name) | Ci(file, step) | Docs(file, line)
    pub tier: TierGuess,     // Fast | Full | Lint | Unknown, from the name and source (§3.2)
    pub ecosystem: Option<Ecosystem>,
}
```

`detect` returns the top candidate the person has agreed to, or one found by convention. Candidates from
`Runner`, `Ci` and `Docs` are **never run without agreement**. They are repository text that an agent can
write, which is the same rule as a declared check (`agent_checks.rs:11-14`). The doctor (§7) is where
they are agreed to, all at once.

### 2.2 Ecosystem detectors (convention: run as-is, like `npm test` today)

Each one is a pure function of the files, with no shell. "Prefer" means the first that matches.

| ecosystem | signs | command |
|---|---|---|
| PHP | `composer.json` `scripts.test` → `composer test`; else `pestphp/pest` in `require-dev` → `vendor/bin/pest`; else `phpunit.xml(.dist)` → `vendor/bin/phpunit`; else `artisan` + `tests/` → `php artisan test` | as named |
| Ruby | `Gemfile` with `rspec` and a `spec/` folder → `bundle exec rspec`; `bin/rails` + `test/` → `bin/rails test`; `Rakefile` with a `test` task → `bundle exec rake test` | |
| JVM | `gradlew` → `./gradlew test`; `build.gradle(.kts)` without a wrapper → `gradle test`; `mvnw` → `./mvnw -q test`; `pom.xml` → `mvn -q test` | |
| .NET | a `*.sln`, else a `*.csproj`/`*.fsproj` at the top level | `dotnet test` |
| Elixir | `mix.exs` | `mix test` |
| Swift | `Package.swift` | `swift test` (an Xcode-only project gets no convention: its scheme is not guessable, so the doctor takes the scheme from CI or docs) |
| Deno | `deno.json(c)` `tasks.test` → `deno task test`; else `deno test` | |
| Dart/Flutter | `pubspec.yaml` with `flutter:` → `flutter test`; else `dart test` | |
| Python (extend) | `uv.lock` → `uv run pytest -q`; `poetry.lock` → `poetry run pytest -q`; `tox.ini` → `tox` (Full); `.venv/bin/pytest` present → that path | |
| Zig, CMake | `build.zig` → `zig build test`; `CMakeLists.txt` with `enable_testing` + a `build/` → `ctest --test-dir build` | second wave |

The existing order (`checks.rs:53-92`) stays for the current five. The new detectors go after Cargo and
before the Makefile, and `Makefile` also accepts a `check:` target.

### 2.3 Commands the repository already documents

| source | how it is read | tier guess |
|---|---|---|
| `package.json`, `composer.json`, `deno.json` scripts/tasks | names `test`, `check`, `lint`, `typecheck`, `test:unit`, `test:fast`, `test:e2e`, `ci` | by name (§3.2) |
| `justfile` | recipe names at column 0 (`name:` / `name *args:`), the same names | by name |
| `Taskfile.yml` / `Taskfile.yaml` | `tasks:` keys, the same names | by name |
| `mise.toml` `[tasks.*]` | the same names | by name |
| CI: `.github/workflows/*.yml`, `.gitlab-ci.yml`, `.circleci/config.yml`, `bitbucket-pipelines.yml` | every `run:`/`script:` step, in job order. Steps that install, check out, set up toolchains, cache, upload, deploy or push are dropped (a list of words: `install`, `npm ci`, `setup-`, `checkout`, `apt-get`, `brew`, `playwright install`, `deploy`, `docker push`, `upload`). `${{ … }}` steps are dropped | Lint for formatters and linters, Full otherwise (CI runs the whole suite) |
| `AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md`, `README.md` | fenced `bash`/`sh`/`console` blocks, or inline code, **under a heading** that contains test/check/verify/lint/CI. A line is a candidate only when its first word is a known runner (the ecosystem commands above, `make`, `just`, `task`, `npm`/`pnpm`/`yarn`/`bun`, `composer`, `php`, `bundle`, `vendor/bin/*`, `./gradlew`, `dotnet`, `mix`, `swift`, `deno`, `cargo`, `go`, `pytest`, `uv`, `tox`) | by name, else Unknown |

YAML: `serde-saphyr` is already in `Cargo.lock` (`Cargo.lock:8179`), so the CI reader uses it through
baaz-core's own dependency line rather than adding a new crate. Docs are read as Markdown text, with no
parser crate.

Docs and CI lines also give the **environment facts** the doctor needs (§7). For example, `AGENTS.md` lines
50–51 in the example say to build assets before Pest and to keep Pest on its own database. The doctor
quotes these lines on its card. Baaz never acts on a sentence it cannot run.

### 2.4 More than one language

`candidates` runs every detector, not the first match. When two ecosystems each have a fast candidate (the
example has `node --test` and Pest), the proposed `check` joins them with `&&` in the order the files were
found. The doctor shows the joined line, so the person sees both.

### 2.5 `environment_cause`, extended

New signs: PHP `vendor/autoload.php` / `Failed opening required`; Laravel `MissingAppKeyException` /
`No application encryption key`, and `Vite manifest not found` (built assets missing); Ruby
`cannot load such file`, `Could not find gem`, `Bundler::GemNotFound`; JVM `Could not resolve all files`,
`JAVA_HOME is not set`; .NET `The SDK 'Microsoft.NET.Sdk' specified could not be found`; databases
`SQLSTATE[08006]`, `could not connect to server`, `Connection refused` with a database port,
`database "…" does not exist`, `ECONNREFUSED`; any shell `No such file or directory` that names a path
that is git-ignored in the lead (checked against §4.4's list, so a test that asserts on a missing file is not
caught). Each sign gets a test that a real test failure printing similar words is **not** taken (the
existing negative test at `checks.rs:325-326` is the model).

### 2.6 Toolchains not on the login PATH

The example's `check` embeds `/opt/homebrew/opt/php@8.5/bin`. That is a keg-only Homebrew formula, and it is
not on any login PATH. In general: projects pin versions (`composer.json` `require.php`, `package.json`
`engines.node`, `.nvmrc`, `.node-version`, `.php-version`, `.ruby-version`, `.python-version`,
`.tool-versions`, `mise.toml`), and the tool on PATH may be the wrong version or missing.

Design: a `path` key (a list, **local overlay only**, §2.7) that Baaz prepends for every command it runs in
the project: setup, check, verify, run and teardown. The doctor fills it. When a needed tool is missing,
or its `--version` fails the project's constraint, it looks in the manager folders that exist on **this**
machine: `$(brew --prefix)/opt/*/bin` (keg-only), `~/.local/share/mise/installs/*/*/bin`,
`~/.asdf/installs/*/*/bin`, `~/.nvm/versions/node/*/bin`, `~/.rbenv/versions/*/bin`, `~/.pyenv/versions/*/bin`,
and `~/.dotnet`. It picks the highest version that satisfies the constraint. It never installs anything.
Nothing found: the doctor card says which tool and version is missing.

### 2.7 One reader, two files

- One reader for `.baaz/project.toml`, in `baaz-core`, using a real TOML parser (the `toml` crate is already
  in `Cargo.lock` through dependencies; add it to `baaz-core`'s `Cargo.toml`). `checks::declared` and
  `worktrees::parse_project_toml` both become views of one `ProjectConfig`. `toml_string` is deleted (rule
  11: delete what a change makes dead).
- **`.baaz/project.toml`**: what the project is. It can be committed and shared.
- **`.baaz/local.toml`**: what this machine needs (`path`, `base_branch` when it is personal, and anything the
  person does not want to commit). The doctor adds it to `.git/info/exclude`, never to `.gitignore`
  (Baaz does not edit tracked files).
- Precedence: the worktree's own `project.toml` (a committed one), else the root's (today,
  `worktrees.rs:778-784`). Then the root's `local.toml` on top, key by key.
- Full key set: `check`, `verify`, `setup`, `teardown`, `run`, `preview_url`, `base_branch`, `copy` (list),
  `link` (list), `path` (list), `[env]` (table, §5.2). `test` stays as an alias of `check`
  (`checks.rs:44`).

### 2.8 Tests (gap 1)

- `the_check_is_found_in_each_kind_of_project` (`checks.rs:281`) grows by one fixture per new ecosystem row
  (§2.2), plus a repo with both npm and composer, which must give both commands.
- `candidates_from_runner_files`: a justfile, Taskfile, composer scripts and deno tasks, each named
  `test`/`check`/`lint`.
- `candidates_from_ci`: a GitHub Actions fixture shaped like the example's `ci.yml`. The kept steps are
  exactly `vendor/bin/pint --test`, `php artisan test` and `bash scripts/ci-browser.sh`. `composer install`,
  `npm ci`, `npx playwright install` and `npm run build` are dropped from check candidates (`npm run build`
  becomes a setup candidate, §7). A `|` block scalar and a `${{ }}` step are covered too.
- `candidates_from_docs`: a heading `## Testing` with a fenced block is read. The same block under
  `## Deploying` is not. A prose line is not.
- `doc_and_ci_candidates_never_run_unagreed`: `detect` on a folder whose only candidates are Ci/Docs gives
  `Parse`.
- `one_reader`: `check = 'a'`, `check = "a \"b\""`, `check = """\nmulti\n"""` and `[env]` are read alike by
  every caller. A `local.toml` key overrides `project.toml`.
- `environment_cause` positive and negative cases per new sign.
- `toolchain_path`: a fake `opt/php@8.5/bin/php` under a temp "brew prefix" passed in (never the real one)
  satisfies `^8.5` and is chosen over a fake `php` 8.3 on PATH.

---

## 3. Gap 2: two tiers, `check` and `verify`

### 3.1 Meaning

- **`check`**: fast, run often. It runs after every goal turn, for a task's verdict, and after each land
  item. Target: under 2 minutes.
- **`verify`**: the full suite, run rarely. It runs once when a goal would be Met, and once per land
  batch, before anything is committed (§3.3). When there is no `verify`, it is `check`, which is today's
  behaviour.

### 3.2 Which candidate is which

Guess by name and source: `lint`, `typecheck`, `test:unit`, `test:fast` and `check` → Fast. `test`, `ci`,
`test:e2e` and CI test steps → Full. Formatters → Lint, which joins `check` because it is fast. Then
**measurement decides** (§3.4). If the Full candidate runs under the budget, `check = verify` = that
candidate. If not, `check` = the Fast candidates (plus Lint), and `verify` = the Full one. If there are no
Fast candidates and the Full one is slow, `check` = Lint plus "the changed files parse", and the doctor
card says plainly that turns are checked lightly and the full suite runs before a land. Baaz does not invent
test subsets. Running only the tests for the changed files is a possible later idea (§11), not part of this
plan.

### 3.3 Where each runs

| moment | today | after |
|---|---|---|
| goal turn ends | `check` (`goals.rs:194`) | `check` |
| goal would be Met | Met when `check` passes | `check` passes → `verify` once → Met. A failing `verify` goes back to the agent with its tail, like a failing check, and counts toward `SAME_FAILURE_LIMIT` |
| task verdict | `check` (`worker_work.rs:242`) | `check` (unchanged) |
| `task_land` | `check` per item in the lead folder, 600 s (`land.rs:324`) | **First**, an integration worktree is cut from the lead's `lead_state` (the same base as its workers), and every item's `base..branch` is applied there (`git apply --3way`, as `land.rs` does). Setup runs there, then `verify`, one at a time per project, with no hold on the person's folder. Pass → land as today, with `check` per item. Fail → nothing lands, the verdict carries the tail, and the person's card offers to land anyway (the same yes as `accepted`, `land.rs:332`). The integration worktree is then torn down (§5.3) and removed |

The integration worktree costs one setup per land batch. That is the price of never running a 12-minute
suite in the folder the person is typing in. When `verify == check`, this step is skipped and land behaves as
it does today.

### 3.4 Timing and deadlines

- Every check and verify run records `(project key, tier, command, seconds, passed)` in a small table in
  `baaz.db`, `check_runs`, owned by `crate::db`. `Outcome.seconds` already exists (`checks.rs:126`). The
  last 10 runs per command are kept.
- **Deadline** = max(3 × the median of passing runs, 5 min), capped at 60 min for `verify` and 20 min for
  `check`. Before any run exists: 10 min for `check` and 45 min for `verify`. The three constants
  (`worker_work.rs:10`, `goals.rs:24`, and the deadline passed to `land_skipping`) become one function
  `checks::deadline(project, tier)`.
- **Slow warning**: when a `check`'s median is over 2 minutes, the goal pill and the task verdict say so in
  one line ("Each turn waits about 6 min for the check"). This is shown once per project per day. The doctor
  re-proposes a split.
- A run killed at its deadline is an environment cause ("stopped after N s"). It is never sent to a worker as
  its fault. Today it is: `environment_cause` does not match the `(stopped after …)` tail
  (`checks.rs:169-171`, `:181-192`).

### 3.5 Tests (gap 2)

- `verify_defaults_to_check`, `local_overrides_verify`.
- `deadline_follows_measurements` (pure function over recorded runs).
- `a_check_killed_at_its_deadline_is_the_environments`.
- `land_runs_verify_once_in_an_integration_worktree`: a temp repo with two task branches and a `verify` that
  writes its cwd to a file. The cwd is not the lead folder, verify ran once, and both items landed.
  `land_does_not_commit_when_verify_fails`: a `verify` that exits 1 leaves the lead HEAD unchanged and the
  branches kept.
- `goal_met_needs_verify` (in `crates/baaz/src/app/sessions/tests/goals.rs`, with the scripted adapter, rule 4).

---

## 4. Gap 3: worktrees that run

### 4.1 `copy` and `link`

- `copy = [".env", ".env.testing", "bootstrap/cache/trip-*.json", "public/data/**"]`: gitignore syntax, the
  same mechanism as `.worktreeinclude` (`copy_included`, `worktrees.rs:606`). Both are read, and
  `.worktreeinclude` stays for compatibility with other agents' tools. Folders are copied by `clonefile`
  (the same call as `clone_folder`, `worktrees.rs:725`), so a matched folder is copied too.
- `link = ["storage/app/media", "public/media", "public/uploads"]`: each is made a **symlink** to the root's
  path, never a copy. Rules: the path must be **git-ignored in the worktree** (otherwise it shows as an
  untracked change and `discard_unused`'s clean test at `:1175` keeps the worktree forever); it must exist in
  the root; anything already there in the worktree is left alone and logged; a tracked path is refused. The
  worker's tool result and the verdict say "writes there land in the project folder", as the linked
  dependencies note does today (`worker_work.rs:146-153`).
- Both are applied in `create_from` right after `copy_included` (`worktrees.rs:464-468`) and before setup,
  and again on `restore` (which re-copies today, `:1344`).

### 4.2 Without a declaration, Baaz decides

When the project declares neither `copy` nor `link`, a classifier over the root's ignored entries
(`git ls-files --others --ignored --exclude-standard --directory`, the same listing `lend_dependencies` uses at
`:684`) gives each entry a kind:

| kind | rule | what happens |
|---|---|---|
| dependency | name in `DEPENDENCY_FOLDERS` | lent (today) |
| env | `.env`, `.env.*` except `*.example`/`*.sample`/`*.dist`, under 64 KB | copied |
| build output | `target`, `dist`, `build`, `out`, `.next`, `.nuxt`, `public/build`, `public/hot`, `.svelte-kit`, `bin`/`obj` beside a `*.csproj` | **never** (the worker builds its own: `lend_dependencies`' rule, `:645-647`); setup builds it (§7) |
| cache/log | `*.log`, `.cache`, `.phpunit.cache`, `.pytest_cache`, `coverage`, `test-results*`, `playwright-report`, `tmp` | skipped |
| large | any other folder over 50 MB or 2,000 files | **linked** |
| small generated | any other file or folder under that | copied |

This is the doctor's first draft (§7). At worktree creation it applies only when the project has no
`.baaz/project.toml` at all, so a declared project is never second-guessed.

### 4.3 "What the lead has that this worktree lacks"

When a check fails with an environment cause (`run_task_check`, `worker_work.rs:303-311`), Baaz lists the
root's ignored entries that are missing in the worktree. It uses the same listing in both folders, minus the
build-output and cache kinds, at most 20 entries. They go:

- into the verdict as `"missing_here": [...]` (for the lead agent),
- onto the task card as one line: "The project folder has files this worktree lacks: `public/build`,
  `.env.testing`, …". Its one action, **Give worktrees these**, writes them to `copy`/`link` in
  `local.toml` (classified as in §4.2) and re-runs the check. Why this is a button and not automatic (the
  plan 85 §1.0 rule): it may copy secrets into folders that agents work in, so the person decides once.

### 4.4 Tests (gap 3)

`link_entries_are_symlinks_and_stay_ignored`, `link_refuses_a_tracked_path`,
`copy_takes_folders_by_clone`, `classifier_kinds` (one fixture per row of §4.2),
`a_discard_still_removes_a_worktree_with_links`, `missing_here_lists_ignored_entries_only`, and
`restore_relinks`. All run in temp repos (rule 4) using the `worktrees/tests.rs` fixtures.

---

## 5. Gap 4: shared resources

### 5.1 `BAAZ_WORKTREE_ID` and `BAAZ_SLOT`

- `BAAZ_WORKTREE_ID`: `w` + the first 10 hex digits of the row's uuid (`Worktree.id`). It is lower case,
  `[a-z0-9]`, and 11 characters, so it is valid as a Postgres, MySQL or SQLite name part, a Redis key prefix, a
  Docker Compose project suffix and a hostname label. It is **never reused**, unlike `BAAZ_PORT`, whose block
  is freed with the row (§1).
- `BAAZ_SLOT`: `(BAAZ_PORT - PORT_BASE) / PORT_BLOCK`, for resources that take a small integer. Docs: a
  Redis DB number is `BAAZ_SLOT % 16`, and it can collide, so prefer a key prefix.
- Both are added in `Worktree::env` (`worktrees.rs:118`). In the project folder itself (`plain_env`, `:1020`)
  `BAAZ_WORKTREE_ID` is **unset**, so a config written `${BAAZ_WORKTREE_ID:-}` falls back to the project's
  normal names.
- The example's `acme_tenx_test_w$BAAZ_PORT` becomes `…_$BAAZ_WORKTREE_ID`.

### 5.2 `[env]`: per-worktree values without editing tracked files

The example edits a **tracked** `.env.testing` and hides the edit with `skip-worktree`. That is brittle: a
worker's `git add -A` can never see it, but a `git stash` or checkout can fail on it. The general pattern
most frameworks support is that a real environment variable wins over a dotenv file (Laravel's dotenv,
Rails, Django settings that read `os.environ`, Node `dotenv` without `override`, Prisma, Compose).

```toml
[env]
DB_DATABASE = "acme_tenx_test_${BAAZ_WORKTREE_ID}"
```

`[env]` values are expanded with `BAAZ_*` and set for every command Baaz starts **in a worktree**: setup,
check, verify, run, teardown, the agent session (`provider_open.rs:124`) and its terminals
(`terminal/host.rs:387`). They are not set in the project folder, where `BAAZ_WORKTREE_ID` is unset. A key
listed in `[env]` whose value would come out empty is left unset.

One known trap, which the doctor checks for: `phpunit.xml` `<env name="DB_DATABASE" force="true">` overrides
the real environment. The example's `phpunit.xml` has no `DB_*` (lines 22–31), so it is safe. The example's
`AGENTS.md` says "Never export `DB_*` around tests". That rule protects the person's own database from a
test run. `[env]` keeps it, because it only ever points a worktree at a database of its own.

### 5.3 `teardown`

- A new key, agreed like `setup` (`Declared::Teardown`, `project_run.rs:187`), run with the same environment.
- **Runs** before a worktree folder goes, in the folder (or in the project root, with the worktree's
  environment, when the folder is already gone): in `discard_unused` (`:1172`), in `remove_folder`
  (`:1265`, which `archive` calls) and in `move_back` (`:1458`). Rule 10 list: every path that deletes a
  worktree row or folder also includes `forget_landed` (`:548`, row only: no teardown, because the folder
  is gone already and teardown ran in `archive`), `release_ended_task` (`:1221`, through the first two),
  `sweep_task_worktrees` (`worker_work.rs:62`, through `release_ended_task` and `archive`), the land path
  (`land.rs`, through `archive`), the integration worktree (§3.3) and the doctor's throwaway worktree (§7).
- **Does not block removal**: there is a 2-minute timeout, and a failure is logged and shown as a toast
  ("The project's teardown failed in …; its database may still exist").
- **Pairs with setup**: a teardown that ran clears the row's setup stamp (`mark_setup`'s column). `restore`
  then runs setup again instead of skipping it (`:1388`), because the database it made is gone.
- Draft for the example: `dropdb --if-exists -p 5433 "acme_tenx_test_${BAAZ_WORKTREE_ID}"`.

### 5.4 Ports in configuration files

The doctor reads `playwright*.config.*` (`webServer.port`, `use.baseURL`), `vite.config.*`
(`server.port`), `docker-compose*.yml`/`compose*.yml` (`ports:`), `.env.testing` (`APP_URL`) and
`phpunit.xml`. It lists every **literal** port as "shared between worktrees", with a one-line suggestion
(`process.env.BAAZ_PORT ?? 8000`, `${BAAZ_PORT:-8000}`). Baaz does not edit them. A lead agent that sees the
warning can. Docker Compose project names are already distinct per worktree because the folder names
differ, so Baaz does not set `COMPOSE_PROJECT_NAME`. Setting it would override a name the project chose.

### 5.5 Database recipes

`baaz-core/src/recipes.rs` holds a small table that the doctor uses to draft `setup`, `teardown` and `[env]`
for a separate test database. It is data, with a test per row:

| stack | read from | setup / teardown / env |
|---|---|---|
| Laravel + pgsql/mysql | `.env.testing` (else `phpunit.xml`) `DB_CONNECTION`, `DB_DATABASE`, `DB_PORT` | `createdb`/`dropdb --if-exists` (or `mysql -e "CREATE DATABASE IF NOT EXISTS"` / `DROP`), `[env] DB_DATABASE` |
| Laravel + sqlite | `DB_DATABASE` path or `:memory:` | nothing (it is a file in the worktree, or memory) |
| Rails | `config/database.yml` `test.database` | `bin/rails db:create db:schema:load` with `[env] DATABASE_URL`; teardown `bin/rails db:drop` |
| Django | `settings*.py` `DATABASES` (name only, read as text) | Django already makes `test_<name>`; `[env]` for the name if `settings` reads the environment, else a warning |
| Prisma / Node | `.env.test` `DATABASE_URL` | `[env] DATABASE_URL` with the database name suffixed; `npx prisma migrate reset --force --skip-seed` in setup |

Anything else gets a warning on the card ("Tests use the database `x`; every worktree shares it"), not a
guess.

### 5.6 Tests (gap 4)

`worktree_id_is_stable_unique_and_name_safe`, `slot_follows_the_port`, `plain_env_has_no_worktree_id`,
`env_table_expands_and_reaches_checks_setup_and_sessions`, `teardown_runs_on_each_removal_path`: one test
per path in the §5.3 list, each with a teardown that touches a marker file in a temp folder.
`teardown_failure_still_removes`, `restore_after_teardown_runs_setup_again`,
`literal_ports_found_in_configs`, and recipe rows against fixture files. None reaches a database. The recipe
tests compare the drafted text only.

---

## 6. Gap 5: base branch

**Status.** At HEAD, `resolve_base` uses the remote default (`worktrees.rs:240-283`). An uncommitted change
in this checkout, by another session on 21 Dec, makes it "the branch the project folder is on", with no fetch.
That fixes the example, where the folder is on `tenx`. It changes behaviour for anyone on a short-lived feature
branch: their new session's worktree starts from that feature branch.

**Design (on top of that change):**
- `base_branch` in `project.toml` or `local.toml` wins when it is set and exists locally. If its upstream
  exists, fetch that branch only, within the old 15 s timeout, and take the local branch when it is ahead.
  That is the docs/90 5.8 rule kept for a declared trunk.
- Otherwise use the folder's current branch (the uncommitted change), or `HEAD` when detached.
- **Shown before the worktree is made.** The new-session row's worktree toggle gains a caption, "From
  `tenx` · `b6e4f01`", read off the UI thread when the toggle is on. `pickers::NewRow` (`crates/baaz/src/session/pickers.rs:28-36`) gains `base: Option<String>`. That is a struct of the
  session picker, not `Harness` or `SessionView` (rule 9). Today the base is said only after the fact, in
  a toast (`worktree.rs:168`).
- The caption opens a two-row menu: the folder's current branch and the project's trunk (`base_branch`, or
  the remote default). Picking one writes `base_branch` to `local.toml`. Why this is a control (plan 85
  §1.0): which line of work a new desk starts from is the person's intent, and no rule can read it when the
  two branches have diverged. Each row has a role and a label (rule 15).
- The doctor proposes `base_branch` when the folder's branch is not the remote default and the two have
  diverged (neither is an ancestor of the other), as in the example. It writes it to `local.toml`.

**Tests:** `base_branch_wins_and_is_fetched_when_tracked`, `base_branch_missing_falls_back_to_current`,
`detached_head_is_head`, `new_row_shows_the_base` (a probe entry, §9).

---

## 7. Gap 6: the project doctor

### 7.1 When it runs

- When a project is added: `adopt_root` (`crates/baaz/src/project_menu.rs:149-150`), and the two other
  places that call `projects.add` (`crates/baaz/src/app.rs:1023`, `crates/baaz/src/app/window_sync.rs:684`).
  Rule 10: those three are every caller of `projects.add` outside `perf_turn.rs` (a bench, excluded).
- **Lazily, with the trigger named:** at the first `delegate`, the first goal, or the first own-worktree
  session in a project that has no `.baaz/project.toml` and no doctor result. That run happens in the
  background and does not block the first task, which uses today's detection.
- From the project menu: **Check project setup** runs it again.
- Never in a capture or test (`crate::runtime::state_isolated()`). The probe shows the card from a fixture.

### 7.2 What it does

1. **Read** (no shell): candidates (§2), classifier (§4.2), recipes (§5.5), literal ports (§5.4), base
   branch (§6) and toolchains (§2.6, which runs `--version` only). The result is a **draft** `ProjectConfig`
   in which every value carries its source.
2. **Ask once, only if needed.** If the draft holds any command taken from repository text (Runner, Ci or
   Docs, or an existing `project.toml`), a card lists those commands with their sources: "Try these in a
   scratch copy?" (**Try** / **Not now**). Commands found by convention and drafted by recipe need no ask,
   which is today's rule for convention checks (`agent_checks.rs:16-17`). `refuses_owner_config`
   (`agent_checks.rs:44`, `:76`) applies to every command.
3. **Dry-run** in a throwaway worktree, `doctor-<id>`, under the worktrees root, cut from the base (§6).
   Lend dependencies, apply copy/link, run `setup` (log beside it, as today), run `check` and time it. If
   `check` fails with an environment cause, the doctor tries **one** repair: add the CI step that builds
   assets (`npm run build`, `vite build`, `bin/rails assets:precompile`, `./gradlew assemble`) to `setup`, or
   add the entries in `missing_here` (§4.3) to `copy`/`link`. It then re-runs once. `verify`, when it
   differs from `check`, runs after the card appears and updates the card when it finishes.
4. **Show** the result card: the drafted file as text, a line per step (✓ setup 48 s · ✓ check 37 s ·
   verify running…), what is shared (§5.4–5.5 warnings), and the quoted doc lines that informed it (§2.3).
   Actions: **Use this** (writes `project.toml` and `local.toml`, adds `local.toml` to `.git/info/exclude`,
   and records agreement for every command in it at once in the `Declared` files), **Open the file** (the
   Files pane), **Not now**.
5. **Clean up**: run `teardown`, then `git worktree remove --force` on **its own** `doctor-*` folder only (the
   one place `--force` is allowed, because Baaz made every file in it), delete its branch, and free its row.
   This runs on every exit path, including Baaz quitting mid-run: a launch sweep removes leftover `doctor-*`
   rows, as `sweep_task_worktrees` does for tasks.

### 7.3 Where it lives

A `ProjectDoctor` entity owned by the projects owner (`session_list`), keyed by project id. Its result is
kept in `baaz.db` (`project_doctor` table: project key, drafted text, step outcomes, finished at). It adds
**no field to `Harness`** (rule 9). The card is drawn in the project's session column, like other cards.

### 7.4 Tests (gap 6)

Pure parts in baaz-core: `draft_for_fixture_repos`, a table of fixture repos (Laravel-like with `.env.testing`
pgsql, Rails, Gradle, .NET, Deno, a Node + PHP mix, and an empty repo) → expected drafted TOML text.
`doctor_asks_only_for_repository_text`. `doctor_cleans_up_on_every_exit` (fail in setup, fail in check,
cancelled, and a crash simulated by a leftover row then a launch sweep). `doctor_repairs_once` (a check that
fails with "Vite manifest not found" until a fake build step has run). `use_this_records_every_agreement`.
App tests use the scripted adapter only (rule 4).

---

## 8. Gap 7: does a `delegate` task's check run with the worktree's environment and its setup done?

**No, on both counts, at HEAD.**

1. **Environment.** `run_task_check` → `checks::run` (`worker_work.rs:298-312`, `checks.rs:135-138`) starts
   `/bin/sh` with Baaz's own environment plus the login PATH. `BAAZ_PORT`, `BAAZ_PROJECT_ROOT` and
   `BAAZ_WORKTREE_PATH` are **not** set, although the worker's own session has them
   (`provider_open.rs:124`). So a worker that runs the check itself and Baaz's verdict can disagree. A
   Playwright check that reads `BAAZ_PORT` falls back to its default port, which is the lead's server. The
   same holds for the goal check (`goals.rs:194`) in a worktree session.
2. **Setup.** The worker opens while setup is still running (`start.rs:594-599`). Setup is fire-and-forget
   (`worktree.rs:196-210`). When the person has not agreed to it and another dialog is up, it is skipped with
   a toast (`worktree.rs:215-219`), and in an orchestra run a dialog is often up. `judge` never asks
   (`worker_work.rs:205-289`). A check that fails because setup did not run is then usually not an
   "environment cause" by the current signs. It is **sent to the worker as its fault** (fix-up turn,
   `worker_work.rs:279-285`), and the worker may "fix" it by editing the project.

**Design.**
- `checks::run(folder, command, deadline, env: &[(String, String)])`. Every caller passes
  `worktrees::env_for_folder` plus `[env]` (§5.2) plus `path` (§2.6): `run_task_check`, the goal check,
  `land.rs`, and the doctor. One test per caller asserts that `BAAZ_PORT` reaches the command.
- **Setup gates the worker and the verdict.** For a task worktree, setup runs **before** `open_worker`
  (`start.rs:594-599` reordered: `run_worktree_setup` returns its outcome and `open_worker` follows it). A
  long setup shows on the worker's row as "Setting up its worktree…". An unagreed setup is asked on the
  **lead's** card (the same card as an unagreed check, `ask_declared_check`), never in a dialog that can be
  skipped.
- `judge` reads the worktree's setup state (the row's stamp plus a new outcome column `setup_outcome`:
  `ran`, `failed: <why>`, `not_agreed`, `none`). Anything other than `ran` or `none` makes the verdict an
  **environment** verdict ("The project's setup did not run here: …"). It is never a fix-up for the worker.
- The same gate applies to an own-worktree session's goal check.

**Tests:** `task_check_sees_the_worktree_env` (a check `test "$BAAZ_PORT" = <port>` passes), `goal_check_sees_the_worktree_env`,
`worker_opens_after_setup`, `unrun_setup_is_an_environment_verdict_not_a_fixup`,
`unagreed_setup_is_asked_on_the_lead_card`. Scripted adapter (rule 4).

---

## 9. Screens and probe entries

Each UI change gets probe entries (`fixtures/uiprobe-entries.txt`, `scripts/uiprobe.py`, and the matching
group in local `AGENTS.md`, checked by `python3 scripts/uiprobe.py --check-docs`):

| entry | screen |
|---|---|
| `composer-new-row-base` | the new-session row with the base caption (§6) |
| `composer-new-row-base-menu` | its two-row menu |
| `doctor-ask` | "Try these in a scratch copy?" with sources (§7.2 step 2) |
| `doctor-running` | the card mid-dry-run |
| `doctor-result` | the result card, verify still running |
| `doctor-result-warnings` | with shared database and literal port warnings |
| `workers-block-missing-here` | a task card with "The project folder has files this worktree lacks" (§4.3) |
| `workers-block-setup-not-run` | an environment verdict from setup (§8) |
| `goal-slow-check` | the goal pill's slow-check line (§3.4) |
| `goal-verifying` | the goal pill while `verify` runs before Met |

Copy has no provider names (rule 14). Each control has a role and a label (rule 15). Colours and sizes come
from tokens (rule 16, `flat-gate.py`).

---

## 10. Stages

Each stage is one branch, gated by the full gate (`docs/99-build/gate.sh cu post`, read the log, then
`cargo build -p baaz`), and Tier V on the entries that stage touches **plus** the worker and goal set
(`workers-*`, `goal-*`). Look at the images (rule 20). Library changes are unlikely. If one is needed, it
follows the tag flow in `AGENTS.md`.

| stage | gaps | contents | depends on | why this order |
|---|---|---|---|---|
| **A. Foundation** | 7, §2.7 | one `project.toml` reader + `local.toml`; `checks::run` takes env; setup gates worker and verdict; `BAAZ_WORKTREE_ID`, `BAAZ_SLOT`, `[env]`, `path`; a deadline-killed run is an environment cause | — | fixes live bugs that send environment failures to workers as their fault; everything later stands on the one reader |
| **B. Base branch** | 5 | builds on the other session's uncommitted `resolve_base` change once it lands; `base_branch`; new-row caption and menu | A (reader) | small, user-visible, and blocks correct own-worktree sessions |
| **C. Detection** | 1 | ecosystem detectors, runner files, CI, docs, multi-language join, `environment_cause` signs, toolchain `path` lookup | A | pure functions, easy to test by fixture |
| **D. Two tiers** | 2 | `verify`, `check_runs` timing, deadlines, slow warning, goal Met after verify, integration-worktree land | A, C (tier guesses) | needs C's tier guesses; the land change is the largest single piece |
| **E. Worktree contents** | 3 | `copy`/`link`, classifier, `missing_here` and its card | A | independent of C and D; can run in parallel with them in another worktree (different files: `worktrees.rs` vs `checks.rs`/`land.rs`) |
| **F. Shared resources** | 4 | `teardown` on every removal path, setup/teardown pairing, recipes, literal-port scan | A, E | teardown is wired into the same removal paths E touches |
| **G. Doctor** | 6 | the entity, the cards, dry-run and repair, launch sweep, lazy trigger | B–F | it composes everything |

**Before Stage A, for the M3.5 run (no code):**
- Workers are cut from the lead folder's HEAD (`worker_work.rs:118-129`), so they start on `tenx` today. Only
  own-worktree sessions start from `main` at HEAD (fixed by the uncommitted change when it lands).
- Agree to the project's `setup` **before** the first `delegate`: open one own-worktree session in the
  project and answer the setup dialog. Otherwise a worker's setup can be skipped silently (§8.2).
- The hand-made check runs in under a minute, inside the 600 s deadline. Do not set the full Pest +
  Playwright suite as `check` until Stage D, because it would be killed at land.
- Drop leftover `acme_tenx_test_w4*` databases by hand after the run. Ports are reused (§1), so a new
  worktree may pick up an old database's contents.

---

## 11. Not in this plan

- Running only the tests for the changed files ("tests touched by the change"). This needs a per-runner
  map from files to tests. It would make `check` fast where no fast candidate exists, but it is a project
  of its own.
- Starting service containers (databases, Redis) per worktree. This plan only names them apart.
- Installing toolchains. The doctor finds them and never installs.
- Non-git projects. Worktrees need git, as today (`start.rs:534-538`).

---

## 12. Open questions for the owner

1. **Integration worktree at land (§3.3).** One extra setup per land batch, in exchange for never running the
   full suite in your folder. Alternatively, run `verify` after landing in your folder, without the ability
   to un-land. The plan picks the integration worktree.
2. **The "Give worktrees these" button (§4.3)** and **the base menu (§6)** are the only new controls. Both
   carry the reason plan 85 §1.0 asks for. Keep them, or decide automatically?
3. **`local.toml` excluded through `.git/info/exclude`.** Is a file Baaz writes into the project acceptable
   when the person has not committed `project.toml`? The example already does this by hand.

---

## 13. Follow-ups from the M3.5 run (23 Dec 2026)

Found while Baaz ran Acme M3.5 Phase A (a Codex writer under a Claude Code lead). Not yet staged.

1. **A worker's question for its lead goes to the person, and the answer never reaches the lead.** The Phase A
   worker asked the lead to amend its scope. Baaz showed the question on the lead's card as "a worker is
   waiting for your answer". The person's answer went back to the worker, so the lead had to be told
   separately in its own composer. A question the worker addresses to the lead should go to the lead as a
   message. One that needs the person should reach the lead with the person's answer attached, because the
   lead is the one that acts on it (amend, land, stop).
2. **Approving a file outside a worker's scope does not widen the scope.** The person approved
   `tests/Browser/journeys.spec.ts` and `config/database.php` (Acme Q30 and Q31). The worker changed them,
   and the judge (`worker_work.rs:227-235`) refused the work for "files outside the task's scope".
   That cost a re-report round. The task's card also showed every criterion as "Not met by the check",
   although the check had passed (49 Node and 7 Pest tests) and only the scope rule failed. Fix both:
   - When the person's answer approves named files, offer to add them to the scope (`amend.scope`).
   - Show a scope-only refusal as just that, and leave the criteria as the check left them.
3. **Token budgets count cache reads, and are charged only when a turn ends.** The Phase A worker was
   stopped at "8.9M against a 2M default".
   - Both providers' `tokens_in` include cached input (Codex `input_tokens`, `provider-codex/src/fold.rs:2450`;
     Claude Code adds `cache_read` and `cache_write`, `provider-claude-code/src/fold.rs:1295-1297`), and
     `charge_turn` (`baaz-core/src/db/tasks.rs:23`) sums them. An agentic turn re-reads its whole context
     on every tool call, so most of the count is cheap cache reads.
   - The default (`tasks.rs:188`, 2M tokens and 60 minutes) and the most a lead may give
     (`goals.rs:459-463`, 5M and 180 minutes on a subscription) are below what one real phase uses, so a lead
     cannot set a budget high enough.
   - A turn is charged only when it finishes, and `stall_tick` (`orchestra/stalls.rs:40`) compares after the
     fact. A single long turn ran to 4.5 times its budget and was then stopped mid re-report.

   The fix:
   - Budget on uncached input plus output, or weight cache reads by their price.
   - Charge from the provider's running token counts during the turn.
   - Warn the lead at 80%.
   - Set the default and the cap from measured phase sizes, not guesses.
4. **A reviewer cannot see the work it reviews.** A reviewer runs Read-only, so it has no shell and can read
   nothing outside its folder. Baaz places it in the writer's worktree only when it is chained `after` the
   writer (`place_for`, `baaz-core/src/tasks.rs:399-408`). Otherwise it lands in the project folder, which
   holds the code from before the writer's change. Even inside the writer's worktree it cannot run
   `git diff` or `git show` against the base. The M3.5 Phase A reviewer started in the lead folder and asked
   the person to create worktrees and diff files by hand.
   - The fix: a reviewer always opens on the reviewed branch, wherever it was asked from.
   - Baaz puts the base-to-tip diff, the commit list and the changed files' base versions in front of it as
     inputs, so it never needs a shell.
   - A `delegate` for a reviewer that names a writer's branch or task, but not `after`, should be placed
     the same way.
   - A reviewer also cannot run anything: the npm scripts a row adds, or a planted-failure proof. Today
     the only evidence for "it runs" is the worker's own report, unless the lead runs it and pastes the
     output into the brief. Baaz should run the task's check, and any commands the brief names as proofs,
     in the reviewed worktree, and give the reviewer their output. Allowing a short list of commands that
     change nothing (`git show`, `git diff`, `git log`) would also do.
5. **Continue ignores typed text on a worker's question.** On the Phase A worker's question card, the owner typed
   an answer and clicked Continue, and nothing happened. Pressing Enter sent it. The cause:
   - `SessionView::answer_question` (`session/questions.rs:226-229`) passes only the ticked options.
   - For a worker's question, `answer_question` (`:241-247`) returns early when none are ticked, and always
     sends `other: None`, so typed text never reaches the worker that way.
   - The fix: Continue sends the typed text as `other` when the field has text, whether or not an option is ticked.
   - Test it on the button's path, not only the Enter path. A provider's question may have the same gap:
     check `answer_provider_question`.

6. **A worker stopped at its budget can never pass, land or release what is chained after it.**
   - The budget stop replaces the task's verdict with `{"needs_you": "spent … tokens"}` (`orchestra/stalls.rs:40-44`),
     which drops the judged verdict (its commits and its check result).
   - `task_land_unproven` only offers tasks whose verdict has commits (`orchestra/landing.rs:80-84`), and
     `task_land` takes only `Passed` (`worker_work.rs:406`). The only way to `Passed` is the judge after a
     `report`, and a resumed worker is stopped again at once because it is still over budget.
   - So the Phase A writer is out of reach: its check exited 0 and the lead had checked its diff, yet
     nothing chained `after` it (the review, then B) can ever start. The card offers the person nothing to clear it.
   - The fix: a budget stop keeps the judged verdict, and the card offers "Take the work as it is" (counted as
     the person's yes, as an unproven land is) and "Give it more" (raising the budget, which the lead's `amend`
     should also allow). A task that the person takes counts as passed for its `after` chain.

7. **Files git ignores but every worker needs are silently left out.** Acme's approved reference screens
   (`design-studies/guide-watercolour/*.jpg`) are ignored by git, and DESIGN.md tells every view change to compare
   against them. `lead_state` lists them as skipped, so B and C workers get DESIGN.md but not the images. The
   `delegate` result listed all 49 one by one among 13,224 skipped paths, which nobody reads. The fix:
   - summarise the skipped files by reason;
   - name skipped files that the brief or the project's docs mention, as a warning;
   - let `.baaz` (§4 `copy`/`link`) mark ignored paths that every worktree needs.
8. **A `delegate` waiting on the person says only `queued`.** The first task waits for the person to agree
   to the project's setup, on a card. `delegate` and `task_status` say `queued`, which the tool's description calls
   "not a stall", so a lead without a kickoff doc would wait forever. The fix: a state that names the
   person's step (`waiting_for_you: agree to the project's setup`) in both the result and the status.

Items 9–29 were found while the person drove the rest of the run (Phases B to E, 23–24 Dec). The M3.5 lead's own
notes (`acme-10x/docs/revival/10x/evidence/m3.5/baaz-notes.md`, 15 entries) agree with them and add L10
and L14, which are project-side.

9. **The lead is woken only when all its tasks have settled** (`orchestra/reports.rs:207-208`). A finished review
   or worker sat unread nine times, for up to 32 minutes, while another task ran. The person had to prompt the
   lead each time.
10. **A task merged by hand stays "Needs you" for good**, with its worktree locked and nothing to dismiss it.
    Five tasks ended this way.
11. **A goal offer misreads a statement as a condition.** "Keep going until … has passed" was offered beside a
    status message.
12. **`task_land` waits silently on the project-check card.** The lead saw only "Landing…", retried, and a second
    identical card appeared. The land sat 20 minutes.
13. **Limits shape the plan.** At 141 of 180 minutes the lead cut B4 to save the by-eye round. Nothing warned the
    worker or the lead as a limit neared.
14. **A land left the lead folder reverting what it had just landed** (`a9916a6`, `check-guide.mjs` back at its
    pre-fix blob). No lock serialises lands on one root, and `put_back` can rewrite a path another land had just
    committed. The likely cause is item 12's retry. This was the most serious issue in the run.
15. **Send becomes Stop in the same place** once a turn starts. The person stopped the lead's turn by accident
    twice.
16. **A card's "Other…" answer is an `AXButton`, not a text field.** No screen reader or automation can type an
    answer.
17. **Cards get buried.** The waiting banner, five "Sent, not read yet" rows, the terminal and the workers list
    covered a worker's question for 14 minutes. "Needs you 2" did not say which.
18. **Worker messages go unread while the lead waits on a card.** Five sat "Sent, not read yet".
19. **An escalation card is a one-way door.** After the lead answered by `task_send`, Skip gave "Codex couldn't
    do that". The task stayed needs_you and the worker could not call `report`.
20. **The workers list cuts off its newest row** at 13 or more workers.
21. **The sidebar reorders under the pointer** and opens the wrong session.
22. **`task_land` refuses large binary diffs** ("git output exceeded the read limit", `git_ops.rs:284-285`), and
    archives the worktree before it reads the diff (`land.rs:280-283`).
23. **Owner-question numbers collide** across worktrees: two branches both added a 34.
24. **A failure notice names neither the action nor the cause** ("Claude Code couldn't do that").
25. **A reviewer's `browser_emulate` and `browser_run` are refused** ("approval policy is never"), so a visual
    review can look but not measure.
26. **The criteria tally counts every review criterion as not proven** ("13 of 41 met" when every phase had
    passed).
27. **A reviewer stopped at its budget loses its findings.** It commits nothing, and `session_read` returns the
    brief, not the findings.
28. **A card moves while the person answers it.** A click meant for option 1 ticked option 4.
29. **The scope check counts files merged in from a branch the worker was told to build on**, so finished,
    green work was refused.

30. **Reviews passed a visibly broken milestone.** The owner found ten obvious visual defects minutes after
    five reviews had passed M3.5 (`acme-10x/…/m3.5/owner-round/`). A reviewer's task passes on any
    report (`judge`, `worker_work.rs:208-213`), so a hold shows as Passed. Visual criteria count as proven with
    nobody looking. A reviewer cannot resize, click or measure. Nobody recorded which screens were opened.

**The improvement run is planned in [docs/101-m35-fix-run.md](101-m35-fix-run.md)**, written for an autonomous
Opus run and reviewed by Fable ([101a](101a-fable-advice.md)). It has nine stages, and its end-to-end proof is an
offline replay of the M3.5 failures.
