# Keep legal notices, including LICENSE.md/LICENCE.md and README files which
# may contain the only copy of a package license. A prunable directory that
# contains any such file is retained rather than deleting its attributions.
function Remove-PrunableNodeModules {
    param([Parameter(Mandatory)][string]$Directory)

    $noticeName = '^(readme|licen[cs]e|copying|copyright|notice|unlicense|authors|third[-_. ]?party(?:[-_. ]?notices?)?)([._ -]|$)'
    $root = (Resolve-Path -LiteralPath $Directory).Path
    $protectedDirs = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)
    $files = @(Get-ChildItem -LiteralPath $root -Recurse -File)
    foreach ($file in $files) {
        if ($file.Name -match $noticeName) {
            $parent = $file.Directory
            while ($parent -and $parent.FullName -ne $root) {
                [void]$protectedDirs.Add($parent.FullName)
                $parent = $parent.Parent
            }
        }
    }

    $files | Where-Object {
        $_.Name -notmatch $noticeName -and (
            $_.Extension -in @(".map", ".ts", ".tsbuildinfo", ".md") -or $_.Name -match '\.d\.(m|c)ts$'
        )
    } | Remove-Item -Force

    $prunableDirs = @(Get-ChildItem -LiteralPath $root -Recurse -Directory | Where-Object {
        $_.Name -in @("@types", "test", "tests", "__tests__", "examples", "docs") -and
            -not $protectedDirs.Contains($_.FullName)
    })
    foreach ($dir in $prunableDirs) {
        if (Test-Path -LiteralPath $dir.FullName) {
            Remove-Item -LiteralPath $dir.FullName -Recurse -Force
        }
    }
}
