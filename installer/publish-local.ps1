# 把一个版本发布到本地文件夹，目录结构和 GitHub Releases 一样，用来测试更新。
# 之后在这个文件夹里运行 python -m http.server 8765，
# 再把环境变量 NOVA_UPDATE_URL 设为 http://127.0.0.1:8765 启动 Nova AI。
param(
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [string] $Exe,
    [Parameter(Mandatory)] [string] $Site,
    [string] $Notes = "$PSScriptRoot\..\RELEASE_NOTES.md",
    [string] $MinVersion = '0.1.0'
)
$ErrorActionPreference = 'Stop'

& "$PSScriptRoot\pack.ps1" -Version $Version -Channel beta -Exe $Exe -Notes $Notes -OutputDir "$Site\packages"
New-Item -ItemType Directory -Force "$Site\v$Version", "$Site\feed" | Out-Null
Copy-Item "$Site\packages\*-$Version-*.nupkg" "$Site\v$Version"
$feed = Get-Content "$Site\packages\releases.beta.json" -Raw | ConvertFrom-Json
$feed | Add-Member MinVersion $MinVersion
$feed | ConvertTo-Json -Depth 5 | Set-Content "$Site\feed\releases.beta.json"
