# Pre-push sensitive-content scan.
#
# Run before every push (standing rule). It fails if the work about to leave
# this machine contains a credential-shaped string, a voice recording, or the
# ear-test directory. It scans three places:
#
#   1. the added lines of `git diff --cached` (or `git diff` when nothing is
#      staged), so a secret cannot ride in a modified tracked file;
#   2. the contents of every untracked, non-ignored file;
#   3. every changed/untracked path name, so a .wav/.raw or a openroom-ear/ file is
#      refused even when its bytes are not text.
#
# Exit 0 = clean, 1 = at least one hit (printed). Never writes to the repo.

$ErrorActionPreference = "Stop"
$root = Split-Path -Parent $PSScriptRoot
Set-Location $root

# Credential-shaped, not the bare words: documentation legitimately says
# "password" and "passcode" (the status ledger and the clean-room vocabulary),
# so a bare word is not a hit. A hit is an assignment to a secret-looking name,
# a real key format, or a private-key header. Logged change: the first version
# matched the bare words and blocked its own ledger; this keeps the signal and
# drops the prose noise. Logged change 2 (2026-11-23): `(?!:)` after the
# `[:=]`, because the project's own `Secret::new(...)` constructor reads as
# `secret:` to the bare pattern and blocked a code change that adds no secret.
# The exclusion is one character wide and only drops the `::` case; every real
# assignment (`secret: "..."`, `api_key = ...`) still matches. Logged change 3
# (2026-11-24): `(?<!NO)` before `passwd`. The sudoers keyword `NOPASSWD:` in
# the Step 0 docs and the audit trail reads as `passwd:` to the bare pattern and
# blocked the push that closes that row; the keyword carries no secret, and a
# real `passwd: <value>` assignment is untouched.
$contentPattern = '(?i)((password|(?<!NO)passwd|secret|api[_-]?key|private[_-]?key|access[_-]?token|auth[_-]?token|client[_-]?secret)\s*[:=](?!:)\s*["'']?[^\s"'']{4,}|BEGIN [A-Z ]*PRIVATE KEY|AKIA[0-9A-Z]{16}|gh[pousr]_[A-Za-z0-9]{20,})'
$pathPattern = '(?i)(\.wav$|\.raw$|(^|[\\/])openroom-ear([\\/]|$))'

$hits = New-Object System.Collections.Generic.List[string]

# The added-line scan, run over both the working diff and the to-be-pushed range.
function Scan-Diff($diff) {
  $currentFile = ""
  foreach ($line in ($diff -split "`n")) {
    if ($line -match '^\+\+\+ b/(.*)$') { $currentFile = $Matches[1]; continue }
    if ($currentFile -eq "scripts/sensitive-scan.ps1") { continue }
    if ($line -match '^\+' -and $line -notmatch '^\+\+\+') {
      if ($line -match $contentPattern) { $hits.Add("DIFF $($line.Trim())") }
    }
  }
}

# 1a. Added lines in the working diff (staged if anything is staged, else the
# worktree).
$staged = (git diff --cached --name-only | Out-String).Trim()
$diffArgs = if ($staged) { @("diff", "--cached", "--unified=0") } else { @("diff", "--unified=0") }
Scan-Diff (git @diffArgs)

# 1b. Added lines in the commits about to be pushed. The working diff above is
# empty once the work is committed — exactly the state "before every push" runs
# in — so the range from the upstream is what actually leaves the machine.
$upstream = (git rev-parse --abbrev-ref --symbolic-full-name '@{upstream}' 2>$null)
if ($LASTEXITCODE -eq 0 -and $upstream) {
  Scan-Diff (git diff "$upstream..HEAD" --unified=0)
}

# 2. Untracked, non-ignored file contents.
foreach ($f in (git ls-files --others --exclude-standard)) {
  if ($f -match $pathPattern) { $hits.Add("PATH $f"); continue }
  # The scanner's own source is the pattern definition, not a secret.
  if ($f -eq "scripts/sensitive-scan.ps1") { continue }
  $m = Select-String -Path $f -Pattern $contentPattern -List -ErrorAction SilentlyContinue
  if ($m) { $hits.Add("FILE $f -> $($m.Line.Trim())") }
}

# 3. Changed and untracked path names (a binary recording has no text to match).
$changed = @()
$changed += (git diff --cached --name-only)
$changed += (git diff --name-only)
if ($upstream) { $changed += (git diff --name-only "$upstream..HEAD") }
$changed += (git ls-files --others --exclude-standard)
foreach ($f in ($changed | Sort-Object -Unique)) {
  if ($f -match $pathPattern) { $hits.Add("PATH $f") }
}

if ($hits.Count -eq 0) {
  Write-Host "sensitive-scan: clean"
  exit 0
}
Write-Host "sensitive-scan: $($hits.Count) hit(s) - do NOT push"
$hits | ForEach-Object { Write-Host "  $_" }
exit 1
