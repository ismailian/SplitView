# Records release files (name, size, SHA-256) in site\releases\latest.json, the
# one place the site reads its downloads from (site\assets\release.js). Run it
# after build-installer.ps1 (which records the Windows setup itself) for the
# Linux/macOS tarballs:  powershell -File packaging\add-release-files.ps1 <files...>
param([Parameter(Mandatory, ValueFromRemainingArguments)][string[]]$Path)
$ErrorActionPreference = 'Stop'
$json = Resolve-Path "$PSScriptRoot\..\site\releases\latest.json"
$m = Get-Content $json -Raw | ConvertFrom-Json
$files = @($m.files | Where-Object { $_ })
foreach ($p in $Path) {
    $item = Get-Item $p
    if ($item.Name -notlike "SplitView_$($m.version)_*") {
        throw "$($item.Name) isn't a $($m.version) file"
    }
    $files = @($files | Where-Object { $_.name -ne $item.Name }) + [pscustomobject][ordered]@{
        name   = $item.Name
        size   = $item.Length
        sha256 = (Get-FileHash $item -Algorithm SHA256).Hash.ToLower()
    }
}
$m | Add-Member -Force files ($files | Sort-Object name)
# No BOM: serde_json rejects one.
[IO.File]::WriteAllText($json, ($m | ConvertTo-Json -Depth 4) + "`n", (New-Object Text.UTF8Encoding $false))
"recorded $($Path.Count) file(s) in $json"
