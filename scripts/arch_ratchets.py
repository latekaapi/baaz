"""Architecture ratchets (docs/95 6.1): counts that may fall, never rise.

Each ratchet counts something in production code (inline `#[cfg(test)]`
modules, `tests.rs` files and `tests/` / `benches/` folders are left out) and
compares it with the start value recorded in `fixtures/architecture-ratchets.json`.
A count above its value fails; a count below it passes and says so, and
`--tighten` writes the lower value as a deliberate act in its own commit.

The ratchets:
- `fields.<Struct>`: fields on `Harness`, `SessionView`, `SessionRuntime`,
  `BrowserView` (CLAUDE.md rule 9: new state goes to an owner).
- `big_files`: production files over 2,000 lines, each held to its size; no
  new file may cross the line.
- `px_literals.aui` / `px_literals.baaz`: `px(<number>` in `aui/src` and
  `baaz/src` (rule 16: sizes are tokens).
- `small_roles`: `TextRole::Caption` and `TextRole::Micro` uses.
- `ignored_writes`: `let _ =` on a database, git, file or process write in
  `baaz-core`, `baaz-browser-core`, `orchestra/` and the providers'
  `child.rs` (an ignored write fails silently).
- `type_literals`: a font size, line height or row height written as a number
  in `aui/src` or `baaz/src` — `text_size(px(14.0))`, `line_height(px(18.0))`,
  or a `const …_LH` / `…_FS` / `…ROW_H` set to a number (rule 16; docs/95 6.2
  moved the last ones into `design/tokens/tokens.json`).
- `undocumented_unsafe`: an `unsafe` block, fn or impl in harness or aui-cef
  (examples included) with no `// SAFETY:` comment in the four lines above it
  (docs/95 6.3; clippy's `undocumented_unsafe_blocks` cannot see aui-cef from
  here, since cargo caps lints on dependencies outside the workspace).
- `lock_unwraps`: `.lock().expect(` / `.lock().unwrap()` (a poisoned lock
  cascades a panic; `LockOrRecover` is the house rule since 1.6).
"""
import json, os, re
from pathlib import Path

BIG = 2000

STRUCTS = {
    "Harness": "crates/baaz/src/app.rs",
    "SessionView": "crates/baaz/src/session.rs",
    "SessionRuntime": "crates/baaz/src/session/runtime.rs",
    "BrowserView": "crates/baaz/src/browser/view.rs",
}

PX = re.compile(r"\bpx\(\s*-?\d")
SMALL_ROLE = re.compile(r"TextRole::(?:Caption|Micro)\b")
TYPE_LITERAL = re.compile(
    r"(?:text_size|line_height)\(px\(\s*\d|"
    r"const\s+[A-Z_]*(?:_LH|_FS|ROW_H|ROW_HEIGHT[A-Z_]*|LINE_H|LINE_HEIGHT|FONT_SIZE)\s*:\s*f32\s*=\s*-?\d"
)
LOCK_UNWRAP = re.compile(r"\.lock\(\)\s*\.\s*(?:expect\(|unwrap\(\))")
IGNORED = re.compile(r"\blet\s+_\s*=")
WRITE = re.compile(
    r"\.execute(?:_batch)?\(|\bgit\b|Command::new|\.spawn\(|\.kill\(|\.wait\(|"
    r"\bfs::(?:write|remove_file|remove_dir_all|rename|create_dir_all|copy)\b|"
    r"\.write_all\(|\.flush\(|\.commit\(|\.set_permissions\("
)


def production_lines(path):
    """The file's lines with every `#[cfg(test)]`-gated item blanked (line
    numbers hold): the attribute, any attributes or comments after it, and
    the item it gates — to its `;` or to the brace that closes it."""
    lines = path.read_text(encoding="utf-8", errors="replace").split("\n")
    out = list(lines)
    gate = re.compile(r"\s*#\[cfg\((?:test|all\(test\b.*|any\(test\b.*)\)\]\s*$")
    i = 0
    while i < len(lines):
        if not gate.match(lines[i]):
            i += 1
            continue
        j = i + 1
        while j < len(lines) and re.match(r"\s*(#\[|//|$)", lines[j]):
            j += 1
        depth, opened, k = 0, False, j
        while k < len(lines):
            text = code(lines[k])
            depth += text.count("{") - text.count("}")
            opened = opened or "{" in text
            if (opened and depth <= 0) or (not opened and text.rstrip().endswith(";")):
                break
            k += 1
        for m in range(i, min(k, len(lines) - 1) + 1):
            out[m] = ""
        i = k + 1
    return out


def rust_files(root):
    for path in sorted(Path(root).rglob("*.rs")):
        parts = path.parts
        if "tests" in parts or "benches" in parts or "examples" in parts or "target" in parts or path.name == "tests.rs":
            continue
        yield path


def code(line):
    """The line without its `//` comment (strings with `//` are rare here)."""
    at = line.find("//")
    return line if at < 0 else line[:at]


UNSAFE = re.compile(r"\bunsafe\s*\{|\bunsafe\s+(?:fn|impl)\b")


def undocumented_unsafe(path):
    """`unsafe` sites in `path` (tests included: an unsafe test is still
    unsafe) with no `SAFETY:` in the four lines above, nor a `# Safety`
    doc section on the item."""
    lines = path.read_text(encoding="utf-8", errors="replace").split("\n")
    n = 0
    for i, line in enumerate(lines):
        if UNSAFE.search(code(line)) and "SAFETY:" not in "\n".join(lines[max(0, i - 4):i + 1]) and "# Safety" not in "\n".join(lines[max(0, i - 12):i]):
            n += 1
    return n


def struct_fields(path, name):
    lines = path.read_text(encoding="utf-8").split("\n")
    start = next(i for i, l in enumerate(lines) if re.match(rf"\s*(pub(\([^)]*\))?\s+)?struct\s+{name}\b.*\{{\s*$", l))
    count, depth = 0, 0
    for line in lines[start:]:
        text = code(line)
        if depth == 1 and re.match(r"\s*(pub(\([^)]*\))?\s+)?[a-z_][a-z0-9_]*\s*:", text):
            count += 1
        depth += text.count("{") - text.count("}")
        if depth == 0 and "}" in text:
            break
    return count


def measure(harness, aui):
    harness, aui = Path(harness), Path(aui)
    counts = {}
    for name, rel in STRUCTS.items():
        counts[f"fields.{name}"] = struct_fields(harness / rel, name)
    crates = sorted(p for p in (harness / "crates").iterdir() if (p / "src").is_dir())
    big = {}
    for krate in crates:
        for path in rust_files(krate / "src"):
            n = sum(1 for l in production_lines(path) if l.strip())
            if n > BIG:
                big[str(path.relative_to(harness))] = n
    counts["big_files"] = big
    for key, root in (("px_literals.aui", aui / "crates" / "aui" / "src"), ("px_literals.baaz", harness / "crates" / "baaz" / "src")):
        counts[key] = sum(len(PX.findall(code(l))) for p in rust_files(root) for l in production_lines(p))
    counts["type_literals"] = sum(
        len(TYPE_LITERAL.findall(code(l)))
        for root in (aui / "crates" / "aui" / "src", harness / "crates" / "baaz" / "src")
        for p in rust_files(root)
        for l in production_lines(p)
    )
    counts["small_roles"] = sum(
        len(SMALL_ROLE.findall(code(l)))
        for root in (aui / "crates" / "aui" / "src", harness / "crates")
        for p in rust_files(root)
        for l in production_lines(p)
    )
    write_roots = [harness / "crates" / "baaz-core" / "src", harness / "crates" / "baaz-browser-core" / "src", harness / "crates" / "baaz" / "src" / "orchestra"]
    write_files = [p for r in write_roots if r.exists() for p in rust_files(r)]
    write_files += [harness / "crates" / "baaz" / "src" / "orchestra.rs"] if (harness / "crates" / "baaz" / "src" / "orchestra.rs").exists() else []
    write_files += sorted(harness.glob("crates/provider-*/src/child.rs"))
    counts["ignored_writes"] = sum(
        1 for p in write_files for l in production_lines(p) if IGNORED.search(code(l)) and WRITE.search(code(l))
    )
    unsafe_roots = [harness / "crates", aui / "crates" / "aui-cef"]
    counts["undocumented_unsafe"] = sum(undocumented_unsafe(p) for root in unsafe_roots if root.exists() for p in sorted(root.rglob("*.rs")) if "target" not in p.parts)
    counts["lock_unwraps"] = sum(
        len(LOCK_UNWRAP.findall(code(l))) for krate in crates for p in rust_files(krate / "src") for l in production_lines(p)
    )
    return counts


def compare(counts, limits):
    """Failures (risen counts) and notes (fallen ones)."""
    fails, falls = [], []
    for key, value in counts.items():
        if key == "big_files":
            held = limits.get("big_files", {})
            for path, n in value.items():
                if path not in held:
                    fails.append(f"big_files: {path} is {n} production lines (over {BIG}, not one of the recorded files)")
                elif n > held[path]:
                    fails.append(f"big_files: {path} grew {held[path]} -> {n}")
                elif n < held[path]:
                    falls.append(f"big_files: {path} {held[path]} -> {n}")
            for path in held:
                if path not in value:
                    falls.append(f"big_files: {path} is under {BIG} now")
            continue
        if key not in limits:
            fails.append(f"{key}: no recorded value (run --tighten once to record it)")
        elif value > limits[key]:
            fails.append(f"{key}: {limits[key]} -> {value} (may fall, never rise)")
        elif value < limits[key]:
            falls.append(f"{key}: {limits[key]} -> {value}")
    return fails, falls


def tightened(counts, limits):
    out = dict(limits)
    for key, value in counts.items():
        if key == "big_files":
            out[key] = {p: n for p, n in sorted(value.items())}
        else:
            out[key] = min(value, limits.get(key, value)) if key in limits else value
    return out


PLANTS = {
    "fields.Harness": ("crates/baaz/src/app.rs", "pub struct Harness {", "pub struct Harness {\n    planted_field: u8,"),
    "px_literals.baaz": ("crates/baaz/src/planted.rs", None, "fn f() -> Pixels { px(3.0) }\n"),
    "small_roles": ("crates/baaz/src/planted.rs", None, "fn f() -> TextRole { TextRole::Micro }\n"),
    "type_literals": ("crates/baaz/src/planted.rs", None, "const ROW_H: f32 = 30.0;\n"),
    "undocumented_unsafe": ("crates/baaz/src/planted.rs", None, "fn f() -> i32 { unsafe { g() } }\n"),
    "lock_unwraps": ("crates/baaz/src/planted.rs", None, "fn f(m: &Mutex<u8>) { m.lock().unwrap(); }\n"),
    "ignored_writes": ("crates/baaz-core/src/planted.rs", None, "fn f(c: &Connection) { let _ = c.execute(\"DELETE\", []); }\n"),
    "big_files": ("crates/baaz/src/planted.rs", None, "fn f() {}\n" * (BIG + 1)),
}
