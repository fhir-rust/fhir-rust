#!/usr/bin/env bash
# Exercise the actual gate without measuring a workspace or contacting a DB.
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/bin" "$tmp/fhir-store/target/llvm-cov"
cp "$root/bin/test-coverage" "$tmp/bin/"
cat > "$tmp/bin/cargo" <<'STUB'
#!/usr/bin/env bash
if [[ " $* " == *" --fail-under-lines "* ]]; then
  [[ "$*" == *"--fail-under-lines 99" ]] || exit 2
  exit "${LLVM_RESULT:-0}"
fi
STUB
chmod +x "$tmp/bin/cargo"
export PATH="$tmp/bin:$PATH"
report="$tmp/fhir-store/target/llvm-cov/cobertura.xml"
gate="$tmp/bin/test-coverage"
cat > "$report" <<'XML'
<coverage>
  <class filename="a.rs"><line number="1" hits="0"/><line number="2" hits="1"/></class>
  <class filename="a.rs"><line number="1" hits="1"/><line number="2" hits="0"/></class>
  <class filename="b.rs"><line number="1" hits="1"/></class>
</coverage>
XML
"$gate" | grep -F '3 of 3'
if LLVM_RESULT=1 "$gate"; then echo 'ignored LLVM failure' >&2; exit 1; fi
sed 's/filename="b.rs"><line number="1" hits="1"/filename="b.rs"><line number="1" hits="0"/' "$report" > "$tmp/missed"
cp "$tmp/missed" "$report"
if "$gate"; then echo 'ignored uncovered line' >&2; exit 1; fi
echo '<coverage/>' > "$report"
if "$gate"; then echo 'accepted empty report' >&2; exit 1; fi
echo 'Coverage gate checks passed'
