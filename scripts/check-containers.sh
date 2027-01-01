#!/usr/bin/env bash
# Static supply-chain, privilege, pinning, and inventory gate for containers
# (spec/containerization-with-podman/).
#
# Zero network, zero container daemon, zero Rust toolchain required.
# Runs in <1s locally and in .github/workflows/gates.yml.
#
# Optional argument: repository root directory (used by test-check-containers.sh).
set -euo pipefail

ROOT="${1:-$(cd "$(dirname "$0")/.." && pwd)}"

python3 - "$ROOT" <<'PY'
import datetime
import pathlib
import re
import sys
import tomllib

root = pathlib.Path(sys.argv[1]).resolve()
errors = []

DIGEST_RE = re.compile(r"^([a-z0-9.-]+(?::[0-9]+)?)/([a-z0-9._/-]+):([a-zA-Z0-9._-]+)@(sha256:[0-9a-f]{64})$")
BLOCKED_REGISTRIES = (
    "docker.io/",
    "index.docker.io/",
    "registry-1.docker.io/",
    "gcr.io/",
    "mirror.gcr.io/",
    "us.gcr.io/",
    "eu.gcr.io/",
    "asia.gcr.io/",
)


def is_google_or_docker(ref: str) -> bool:
    low = ref.lower()
    if any(low.startswith(prefix) for prefix in BLOCKED_REGISTRIES):
        return True
    first = low.split("/", 1)[0]
    if first == "pkg.dev" or first.endswith(".pkg.dev"):
        return True
    return False


# 1. Required files & no Dockerfile/docker-compose files.
cf_path = root / "Containerfile"
oracle_path = root / "containers" / "oracle" / "Containerfile"
ci_path = root / ".containerignore"
lock_path = root / "containers" / "images.lock"
exc_path = root / "containers" / "exceptions.toml"
doc_path = root / "doc" / "containerization-with-podman.md"

for p in (cf_path, oracle_path, ci_path, lock_path, exc_path, doc_path):
    if not p.is_file():
        errors.append(f"missing required file: {p.relative_to(root)}")

for bad_name in ("Dockerfile", "docker-compose.yml", "docker-compose.yaml", "compose.yml", "compose.yaml"):
    if (root / bad_name).exists():
        errors.append(f"forbidden Docker filename at repo root: {bad_name} (use Containerfile / Podman)")

if errors:
    for e in errors:
        print(f"FAIL {e}", file=sys.stderr)
    sys.exit(1)

# 2. Parse containers/images.lock.
lock_refs = {}
flagged_keys = []
for lineno, line in enumerate(lock_path.read_text(encoding="utf-8").splitlines(), 1):
    s = line.strip()
    if not s or s.startswith("#"):
        continue
    parts = [p.strip() for p in s.split("|")]
    if len(parts) != 7:
        errors.append(f"containers/images.lock:{lineno}: expected 7 fields, got {len(parts)}")
        continue
    key, reg_repo, tag, digest, human_ver, role, status = parts
    full_ref = f"{reg_repo}:{tag}@{digest}"
    if not DIGEST_RE.match(full_ref):
        errors.append(f"containers/images.lock:{lineno}: invalid fully-qualified digest ref: {full_ref}")
    if not human_ver:
        errors.append(f"containers/images.lock:{lineno}: missing human-readable version")
    lock_refs[f"{reg_repo}:{tag}"] = full_ref
    lock_refs[key] = full_ref
    if status.startswith("flagged:"):
        flagged_keys.append((key, reg_repo, tag, status))
    elif is_google_or_docker(full_ref):
        errors.append(f"containers/images.lock:{lineno}: {key} must be flagged as a Docker Hub or Google dependency")

if not lock_refs:
    errors.append("containers/images.lock is empty")

# 3. Validate Containerfile.
cf_text = cf_path.read_text(encoding="utf-8")
stages = []
declared_args = {}
last_from = None
stage_user = None
stage_entrypoint = None
stage_names = []
builder_default = None
for lineno, raw in enumerate(cf_text.splitlines(), 1):
    line = raw.strip()
    if not line or line.startswith("#"):
        continue
    m_arg = re.match(r"^ARG\s+([A-Za-z_][A-Za-z0-9_]*)(?:=(.*))?$", line)
    if m_arg:
        aname = m_arg.group(1)
        declared_args[aname] = m_arg.group(2) or ""
        # Only an ARG before the first FROM is substituted into a FROM line.
        if aname == "BUILDER_BASE" and last_from is None:
            builder_default = m_arg.group(2)
        if re.search(r"(SECRET|PASSWORD|TOKEN|PRIVATE_KEY|API_KEY)", aname, re.I):
            errors.append(f"Containerfile:{lineno}: secret-like build ARG {aname} is forbidden")
    m_env = re.match(r"^ENV\s+(.+)$", line)
    if m_env:
        for k in re.findall(r"\b([A-Za-z_][A-Za-z0-9_]*)=", m_env.group(1)):
            if re.search(r"(SECRET|PASSWORD|TOKEN|PRIVATE_KEY|API_KEY)", k, re.I):
                errors.append(f"Containerfile:{lineno}: secret-like ENV {k} is forbidden")
    m_from = re.match(r"^FROM\s+(?:--[^\s]+\s+)*([^\s]+)(?:\s+AS\s+([A-Za-z0-9_.-]+))?$", line, re.I)
    if m_from:
        img = m_from.group(1)
        stage_name = m_from.group(2)
        if last_from is not None:
            stages.append((last_from, stage_user, stage_entrypoint))
        last_from = img
        stage_user = None
        stage_entrypoint = None
        if img in ("${BUILDER_BASE}", "$BUILDER_BASE"):
            # The argument can be overridden for an offline rebuild. What it
            # is by default must still be pinned.
            pinned = builder_default in lock_refs.values() and not is_google_or_docker(builder_default)
            if builder_default not in stage_names and not pinned:
                errors.append(
                    f"Containerfile:{lineno}: BUILDER_BASE default must be an earlier stage "
                    f"or an image in containers/images.lock, got {builder_default!r}"
                )
        elif img != "scratch":
            if not DIGEST_RE.match(img):
                errors.append(f"Containerfile:{lineno}: FROM image must be fully qualified and @sha256-pinned: {img}")
            elif is_google_or_docker(img):
                errors.append(f"Containerfile:{lineno}: FROM image must not depend on Docker Hub or Google: {img}")
            else:
                tag_part = img.split("@", 1)[0]
                if tag_part not in lock_refs:
                    errors.append(f"Containerfile:{lineno}: FROM image {tag_part} not listed in containers/images.lock")
                elif lock_refs[tag_part] != img:
                    errors.append(f"Containerfile:{lineno}: digest does not match containers/images.lock: {img}")
        if stage_name:
            stage_names.append(stage_name)
        continue
    m_user = re.match(r"^USER\s+([^\s]+)$", line, re.I)
    if m_user:
        stage_user = m_user.group(1)
    m_ep = re.match(r"^ENTRYPOINT\s+(.+)$", line, re.I)
    if m_ep:
        stage_entrypoint = m_ep.group(1).strip()

if last_from is not None:
    stages.append((last_from, stage_user, stage_entrypoint))

if not stages:
    errors.append("Containerfile: no FROM stages found")
else:
    final_from, final_user, final_ep = stages[-1]
    if final_from != "scratch":
        errors.append(f"Containerfile: final runtime stage must be 'FROM scratch', got {final_from!r}")
    if not final_user or not re.match(r"^([1-9][0-9]*):([1-9][0-9]*)$", final_user):
        errors.append(f"Containerfile: final stage must set explicit non-root numeric USER uid:gid, got {final_user!r}")
    if not final_ep or not (final_ep.startswith("[") and final_ep.endswith("]")):
        errors.append(f"Containerfile: final stage must use exec-form JSON array ENTRYPOINT, got {final_ep!r}")

# SV1.10a requires a dynamic loader and a local Debian base. Keep this
# exception separate from the static image's FROM scratch requirement.
oracle = oracle_path.read_text(encoding="utf-8")
bases = re.findall(r"(?im)^\s*FROM\s+(\S+)", oracle)
if bases != [lock_refs.get("mariadb-test"), "toolchain", "toolchain", "localhost/fhir-rust/debian-base:bookworm"]:
    errors.append("Oracle stages must use locked AlmaLinux and the local Debian bookworm base")
runtime = oracle.rsplit("\nFROM ", 1)[-1]
if re.findall(r"(?im)^\s*USER\s+(\S+)", runtime) != ["65532:65532"]:
    errors.append("Oracle runtime must run as 65532:65532")
if re.findall(r"(?im)^\s*ENTRYPOINT\s+(.+)$", runtime) != ['["/usr/local/bin/fhir_axum-cli"]']:
    errors.append("Oracle runtime requires the server exec-form ENTRYPOINT")
if re.search(r"(?im)^\s*(?:ARG|ENV)\s+[^\n]*(?:SECRET|PASSWORD|TOKEN|PRIVATE_KEY|API_KEY)", oracle.replace("\\\n", " ")):
    errors.append("Oracle build must not include secret-like ARG or ENV")
client = oracle.partition(" AS client\n")[2].partition("\nFROM ")[0]
if (len(set(re.findall(r"sha=([a-f0-9]{64})\b", client))) != 2
        or not re.search(r'echo "\$sha  \$file" \| sha256sum -c -;[^;]*unzip ', client)):
    errors.append("Oracle client requires both SHA-256 pins and verification before extraction")

# 4. Validate .containerignore excludes secrets and build clutter.
ci_lines = [l.strip() for l in ci_path.read_text(encoding="utf-8").splitlines() if l.strip() and not l.strip().startswith("#")]
for required_pat in (".git", "target", ".env", ".key", ".pem"):
    if not any(required_pat in l for l in ci_lines):
        errors.append(f".containerignore: missing exclusion matching {required_pat!r}")

# 5. Validate fhir-*/scripts/db.sh image pinning and loopback bindings.
# db.sh builds these two images from a pinned base. The TLS job and
# disposable volume ownership also depend on the final numeric user.
fixtures = {
    "fhir-postgresql": ("postgres", "postgres-test", "19", "26:26"),
    "fhir-mariadb": ("mariadb", "mariadb-test", "11.4", "998:998"),
}
for port, (directory, key, version, user) in fixtures.items():
    path = root / port / "scripts" / directory / "Containerfile"
    if not path.is_file():
        errors.append(f"missing {key} Containerfile")
        continue
    recipe = path.read_text(encoding="utf-8")
    bases = re.findall(r"(?im)^\s*FROM\s+(\S+)", recipe)
    if bases != [lock_refs.get(key)] or is_google_or_docker(bases[0]):
        errors.append(f"{key} must use the locked independent base")
    if re.findall(r"(?im)^\s*USER\s+(\S+)", recipe) != [user]:
        errors.append(f"{key} must run as {user}")

db_scripts = sorted(root.glob("fhir-*/scripts/db.sh"))
for script in db_scripts:
    rel = script.relative_to(root)
    text = script.read_text(encoding="utf-8")
    # A published port is only as private as the default of ${BIND}.
    loopback_bind = False
    for lineno, line in enumerate(text.splitlines(), 1):
        stripped = line.strip()
        if stripped.startswith("#"):
            continue
        m_bind = re.match(r"^(?:export\s+)?BIND=(.*)$", stripped)
        if m_bind:
            if re.fullmatch(r'"?(?:\$\{[A-Z0-9_]+:-(?:127\.0\.0\.1|\[::1\])\}|127\.0\.0\.1|\[::1\])"?', m_bind.group(1)):
                loopback_bind = True
            else:
                errors.append(f"{rel}:{lineno}: BIND must default to loopback, got {m_bind.group(1)}")
        m_img = re.fullmatch(r'IMAGE="\$\{[A-Z_]+:-([^"}]+)\}"', stripped)
        if not m_img:
            m_img = re.fullmatch(r'IMAGE="([^$"]+)"', stripped)
        if m_img:
            ref = m_img.group(1)
            if rel.parts[0] in fixtures and ref == "$LOCAL_IMAGE":
                _, key, version, _ = fixtures[rel.parts[0]]
                if f"LOCAL_IMAGE=localhost/fhir-rust/{key}:{version}" not in text.splitlines():
                    errors.append(f"{rel}:{lineno}: unexpected local {key} image")
                continue
            if not DIGEST_RE.match(ref):
                errors.append(f"{rel}:{lineno}: default IMAGE must be fully qualified and @sha256-pinned: {ref}")
            else:
                tag_part = ref.split("@", 1)[0]
                if tag_part not in lock_refs:
                    errors.append(f"{rel}:{lineno}: IMAGE {tag_part} not listed in containers/images.lock")
                elif lock_refs[tag_part] != ref:
                    errors.append(f"{rel}:{lineno}: IMAGE digest differs from containers/images.lock")
        # Check -p port publishing binds to loopback / ${BIND} (which defaults to 127.0.0.1).
        for m_port in re.finditer(r'(?:^|\s)(?:-p|--publish)[\s=]+"?([^"\s]+:[^"\s]+)"?', stripped):
            spec = m_port.group(1)
            if spec.startswith("${BIND}:") and not loopback_bind:
                errors.append(f"{rel}:{lineno}: BIND must default to loopback; no BIND= precedes '-p {spec}'")
            if not (spec.startswith("127.0.0.1:") or spec.startswith("${BIND}:") or spec.startswith("[::1]:")):
                errors.append(f"{rel}:{lineno}: non-loopback port publish '-p {spec}' (bind to 127.0.0.1 or ${{BIND}})")

# 6. Validate GitHub workflows and Woodpecker pipelines.
workflow_files = (
    sorted(root.glob(".github/workflows/*.yml"))
    + sorted(root.glob(".github/workflows/*.yaml"))
    + sorted(root.glob("fhir-*/.woodpecker/*.yaml"))
)
for wf in workflow_files:
    rel = wf.relative_to(root)
    text = wf.read_text(encoding="utf-8")
    if wf.parent.name == ".woodpecker":
        port = wf.parent.parent.name
        # A Fedora step starts with no Cargo. It must enter its own port
        # through the shared bootstrap before executing Rust commands.
        for step in re.split(r"(?m)^  - name: ", text)[1:]:
            if not re.search(r"(?m)^    image: \*rust$", step):
                continue
            first = re.search(r"(?m)^    commands:\s*\n      - (.+)$", step)
            if not first or first[1] != f". ./scripts/woodpecker-rust.sh {port}":
                errors.append(f"{rel}: {step.splitlines()[0]} must bootstrap Rust for {port}")
    for lineno, line in enumerate(text.splitlines(), 1):
        stripped = line.strip()
        if stripped.startswith("#"):
            continue
        # An unquoted ":: " in a Cargo command turns the command into a
        # YAML mapping. Two such filters make the whole pipeline invalid.
        if ".woodpecker" in wf.parts and stripped.startswith("- cargo test ") and ":: " in stripped:
            errors.append(f"{rel}:{lineno}: quote the Cargo command containing Rust module filters")
        # Catch YAML image: <ref> and anchor definitions like - &rust "registry.example/..."
        m_img = re.match(r"^image:\s*['\"]?([^'\"\s#]+)['\"]?", stripped)
        if not m_img:
            m_img = re.match(r"^-\s*&[a-zA-Z0-9_-]+\s+['\"]?([^'\"\s#]+)['\"]?", stripped)
        if m_img:
            ref = m_img.group(1)
            if stripped.startswith("- &rust ") and ref != lock_refs.get("builder-fedora"):
                errors.append(f"{rel}:{lineno}: Woodpecker Rust steps require the locked Fedora image")
            if ref.startswith("*"):
                continue  # YAML alias pointing to an already-checked anchor
            if not DIGEST_RE.match(ref):
                errors.append(f"{rel}:{lineno}: image reference must be fully qualified and @sha256-pinned: {ref}")
            else:
                tag_part = ref.split("@", 1)[0]
                if tag_part not in lock_refs:
                    errors.append(f"{rel}:{lineno}: image {tag_part} not listed in containers/images.lock")
                elif lock_refs[tag_part] != ref:
                    errors.append(f"{rel}:{lineno}: image digest differs from containers/images.lock")
        if wf.parent.name == "workflows":
            if re.search(r'\brm\s+-[a-z]*f?\s+.*podman\b', stripped):
                errors.append(f"{rel}:{lineno}: workflow must not delete podman binary")
            if re.search(r'(^|[:;&|]\s*)(sudo\s+)?docker\s+(run|exec|build|pull|push)\b', stripped):
                errors.append(f"{rel}:{lineno}: workflow must use podman, not docker CLI")

# 7. Validate containers/exceptions.toml.
exc_doc = tomllib.loads(exc_path.read_text(encoding="utf-8"))
today = datetime.datetime.now(datetime.timezone.utc).date()
for idx, exc in enumerate(exc_doc.get("exception", []), 1):
    for field in ("id", "package", "reason", "owner", "mitigation", "expires"):
        val = exc.get(field)
        if not val or not str(val).strip():
            errors.append(f"containers/exceptions.toml: exception #{idx} missing required field '{field}'")
    exp_raw = exc.get("expires")
    if exp_raw:
        try:
            exp_date = datetime.date.fromisoformat(str(exp_raw))
            if exp_date < today:
                errors.append(f"containers/exceptions.toml: exception {exc.get('id', idx)} expired on {exp_date}")
        except ValueError:
            errors.append(f"containers/exceptions.toml: exception {exc.get('id', idx)} has invalid expires date {exp_raw!r}")

# 8. Validate dependency inventory doc names every locked image and flagged status.
doc_text = doc_path.read_text(encoding="utf-8")
for key, reg_repo, tag, status in flagged_keys:
    if f"{reg_repo}:{tag}" not in doc_text and key not in doc_text:
        errors.append(f"doc/containerization-with-podman.md: flagged dependency {reg_repo}:{tag} ({key}) is not documented")
for key, ref in list(lock_refs.items()):
    if ":" not in key and key not in doc_text and ref.split("@", 1)[0] not in doc_text:
        errors.append(f"doc/containerization-with-podman.md: image {key} ({ref.split('@', 1)[0]}) missing from inventory")

if errors:
    for e in errors:
        print(f"FAIL {e}", file=sys.stderr)
    print(f"FAIL: {len(errors)} container policy violation(s) found.", file=sys.stderr)
    sys.exit(1)

print(
    f"OK: Containerfile, .containerignore, {len(db_scripts)} db.sh script(s), "
    f"{len(workflow_files)} workflow file(s), images.lock, exceptions.toml, and inventory doc verified."
)
PY

if [ -f "$ROOT/scripts/container-smoke-test.sh" ] && command -v shellcheck >/dev/null 2>&1; then
  shellcheck \
    "$ROOT"/scripts/*container*.sh \
    "$ROOT"/scripts/woodpecker-*.sh \
    "$ROOT"/fhir-postgresql/scripts/postgres/*.sh \
    "$ROOT"/fhir-mariadb/scripts/mariadb/*.sh \
    "$ROOT"/fhir-mariadb/scripts/test-tls.sh \
    "$ROOT"/fhir-mariadb/scripts/db.sh \
    "$ROOT"/fhir-postgresql/scripts/db.sh \
    "$ROOT/scripts/check-containers.sh" \
    "$ROOT/scripts/test-check-containers.sh" \
    "$ROOT/scripts/update-container-digests.sh" \
    "$ROOT"/containers/oracle/*.sh \
    "$ROOT"/containers/base/*.sh
fi
