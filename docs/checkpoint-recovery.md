# Recover files after an interrupted checkpoint restore

A checkpoint represents files, not Git history or the staging area. WuIDE writes
a recovery point before replacing files and updates it before deleting extra
files. A complete restore discards this temporary point. If a restore is
interrupted or only partially successful, the recovery manifest and its
shadow Git ref remain; the session log gives the manifest's absolute path.

Do not start another agent turn while reviewing a partial restore. The
initiating chat's queued prompts are left for manual review.

## Find the recovery point

The manifest is normally located under WuIDE's data directory at
`agent_checkpoints/<worktree-key>/recoveries/<id>.json`. The sibling
`repo.git` directory (one level above `recoveries`) is the shadow store.
The manifest contains the original worktree and checkout identity, creation
time, and a `commit` field of the form
`refs/checkpoint-recovery/<id>`. Do not replace or edit the real project's
`.git` directory.

Recovery data can contain files that a restore would otherwise have
overwritten or deleted, including an affected ignored file. Keep the
manifest and shadow repository private. This is not a complete system backup:
unrelated ignored files and the worktree contents of nested Git repositories
are not included.

## Extract to an empty directory first

These commands read the recovery ref without modifying the project, its
Git index, or the shadow repository's refs. They use a separate temporary
index, materialize the files in a new empty directory, and leave that
directory available for inspection. Compare it with your actual project;
copy only the files you intentionally want to recover. Never run
`checkout-index -f` against the existing project.

Use a fresh terminal with no Git repository-location environment overrides
and replace the sample manifest path with the absolute path from the log.

### Windows PowerShell

```powershell
$manifestPath = 'C:\path\to\recoveries\id.json'
$manifest = Get-Content -Raw -LiteralPath $manifestPath | ConvertFrom-Json
$ref = [string]$manifest.commit
if ($ref -notmatch '^refs/checkpoint-recovery/[0-9a-f-]{36}$') {
    throw 'Invalid recovery ref'
}
$shadow = Join-Path (Split-Path (Split-Path $manifestPath -Parent) -Parent) 'repo.git'
$out = Join-Path ([IO.Path]::GetTempPath()) ("wuide-recovery-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $out | Out-Null
$index = "$out.index"
$previousIndex = $env:GIT_INDEX_FILE
try {
    $env:GIT_INDEX_FILE = $index
    git -C $out "--git-dir=$shadow" "--work-tree=$out" -c core.autocrlf=false -c core.safecrlf=false read-tree $ref
    if ($LASTEXITCODE -ne 0) { throw 'Could not read the recovery tree' }
    git -C $out "--git-dir=$shadow" "--work-tree=$out" -c core.autocrlf=false -c core.safecrlf=false checkout-index -a
    if ($LASTEXITCODE -ne 0) { throw 'Recovery extraction failed' }
    Write-Output "Recovered files: $out"
} finally {
    Remove-Item -LiteralPath $index -ErrorAction SilentlyContinue
    if ($null -eq $previousIndex) {
        Remove-Item Env:GIT_INDEX_FILE -ErrorAction SilentlyContinue
    } else {
        $env:GIT_INDEX_FILE = $previousIndex
    }
}
```

### macOS or Linux

Copy the `commit` value from the manifest into the `ref` variable.

```bash
manifest='/absolute/path/to/recoveries/id.json'
ref='refs/checkpoint-recovery/id'
shadow="$(dirname "$(dirname "$manifest")")/repo.git"
out="$(mktemp -d)"
index="$out.index"
(
    set -e
    trap 'rm -f "$index"' EXIT
    export GIT_INDEX_FILE="$index"
    cd "$out"
    git --git-dir="$shadow" --work-tree="$out" -c core.autocrlf=false -c core.safecrlf=false read-tree "$ref"
    git --git-dir="$shadow" --work-tree="$out" -c core.autocrlf=false -c core.safecrlf=false checkout-index -a
    printf 'Recovered files: %s\n' "$out"
)
```

If a ref or manifest is missing, or extraction fails, stop and inspect the
log; do not guess a different ref. Old checkpoints without checkout identity
are refused rather than risk writing a different repository at the same
path. Recovery points also do not make concurrent external filesystem
changes safe, so stop other editors or processes that write these files
before manually applying the recovered contents.
