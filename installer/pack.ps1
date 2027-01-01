# 用 Velopack 打包一个版本：安装包、完整包，以及相对 OutputDir 里上一版的增量包。
# 需要先装好 vpk：dotnet tool install -g vpk --version 1.2.161
param(
    [Parameter(Mandatory)] [string] $Version,
    [Parameter(Mandatory)] [ValidateSet('stable', 'beta')] [string] $Channel,
    [string] $Exe = "$PSScriptRoot\..\target\release\nova-app.exe",
    [string] $Notes = "$PSScriptRoot\..\RELEASE_NOTES.md",
    [string] $OutputDir = "$PSScriptRoot\..\target\installer"
)
$ErrorActionPreference = 'Stop'

$files = Join-Path ([IO.Path]::GetTempPath()) "nova-pack-$PID"
New-Item -ItemType Directory -Force $files | Out-Null
Copy-Item $Exe "$files\nova-app.exe"
try {
    # packId 决定安装位置 %LOCALAPPDATA%\NovaAI，卸载时整个文件夹会被删掉。
    # 聊天记录在 %LOCALAPPDATA%\nova-ai，两者不能同名。
    vpk pack --packId NovaAI --packTitle 'Nova AI' --packAuthors 'Nova AI' `
        --packVersion $Version --channel $Channel `
        --packDir $files --mainExe nova-app.exe `
        --icon "$PSScriptRoot\..\crates\nova-app\assets\nova.ico" `
        --releaseNotes $Notes --noPortable --outputDir $OutputDir
    if ($LASTEXITCODE) { throw "vpk 失败：$LASTEXITCODE" }
} finally {
    Remove-Item -Recurse -Force $files
}
