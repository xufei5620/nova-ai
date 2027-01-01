# 在干净的 Windows 上真实地试一遍：从旧安装包换过来、更新、更新失败、卸载。
# 会安装和卸载 Nova AI，只在 CI 或测试机上运行。
# 用法：installer\test.ps1 -OldInstaller nova-ai-setup.exe
param([Parameter(Mandatory)] [string] $OldInstaller)
$ErrorActionPreference = 'Stop'

$root = "$env:LOCALAPPDATA\NovaAI"
$oldApp = "$env:LOCALAPPDATA\Programs\Nova AI"
$oldKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\{6C2B0B7E-3C0B-4D7B-9B0E-5E1F6A0D9A51}_is1'
$links = "$([Environment]::GetFolderPath('Desktop'))\Nova AI.lnk", "$([Environment]::GetFolderPath('Programs'))\Nova AI.lnk"
$work = Join-Path ([IO.Path]::GetTempPath()) "nova-update-test-$PID"
$log = "$work\probe.log"
$probe = "$PSScriptRoot\..\target\release\examples\probe.exe"
New-Item -ItemType Directory "$work\packages", "$work\site\feed" | Out-Null
Set-Content "$work\notes.md" 'notes'

function Assert($ok, $what) {
    if (!$ok) {
        if (Test-Path $log) { Get-Content $log | Out-Host }
        Get-ChildItem $root -Recurse -Depth 2 -ErrorAction Ignore | Out-Host
        Get-ChildItem $root -Recurse -Filter '*.log' -ErrorAction Ignore | Get-Content -Tail 60 | Out-Host
        throw "失败：$what"
    }
    Write-Host "通过：$what"
}
function WaitLog($line) {
    for ($i = 0; $i -lt 300; $i++) {
        if ((Test-Path $log) -and ((Get-Content $log) -contains $line)) { return $true }
        Start-Sleep -Milliseconds 200
    }
    return $false
}
function Installed { ([xml](Get-Content "$root\current\sq.version")).package.metadata.version }
function Publish($version, $minVersion = '0.1.0') {
    & "$PSScriptRoot\pack.ps1" -Version $version -Channel beta -Exe $probe -Notes "$work\notes.md" -OutputDir "$work\packages"
    New-Item -ItemType Directory "$work\site\v$version" | Out-Null
    Copy-Item "$work\packages\*-$version-*.nupkg" "$work\site\v$version"
    $feed = Get-Content "$work\packages\releases.beta.json" -Raw | ConvertFrom-Json
    $feed | Add-Member MinVersion $minVersion
    $feed | ConvertTo-Json -Depth 5 | Set-Content "$work\site\feed\releases.beta.json"
}

# 旧版：装好，并放一份假的聊天记录。
New-Item -ItemType Directory -Force "$env:LOCALAPPDATA\nova-ai" | Out-Null
Set-Content "$env:LOCALAPPDATA\nova-ai\keep.txt" 'chat'
Start-Process $OldInstaller '/VERYSILENT /SUPPRESSMSGBOXES /CURRENTUSER /TASKS=desktopicon' -Wait
Assert ((Test-Path "$oldApp\nova-app.exe") -and (Test-Path $links[0]) -and (Test-Path $links[1])) '旧版已安装'

$env:NOVA_PROBE_LOG = $log
Publish '9.0.0-beta.1'
$setup = (Get-ChildItem "$work\packages\*Setup.exe").FullName

# 旧版开着时删不掉，要完整留着；下次启动再删。
$held = [IO.File]::Open("$oldApp\nova-app.exe", 'Open', 'Read', 'Read')
Start-Process $setup '--silent' -Wait
Assert ((Installed) -eq '9.0.0-beta.1') '新安装包已安装'
Assert ((Test-Path "$oldApp\unins000.exe") -and (Test-Path $oldKey)) '旧版正在运行时不动它'
$held.Close()
Start-Process "$root\current\nova-app.exe" -Wait
Assert (!(Test-Path $oldApp) -and !(Test-Path $oldKey)) '旧版已卸载'
$shell = New-Object -ComObject WScript.Shell
foreach ($link in $links) {
    Assert ((Test-Path $link) -and $shell.CreateShortcut($link).TargetPath.StartsWith($root, 'OrdinalIgnoreCase')) "快捷方式指向新版：$link"
}

# 从本地服务器检查、下载增量包、重启更新。
$port = 8765
$server = Start-Process python "-m http.server $port --bind 127.0.0.1 --directory `"$work\site`"" -PassThru -WindowStyle Hidden -RedirectStandardError "$work\server.log"
$env:NOVA_UPDATE_URL = "http://127.0.0.1:$port"
try {
    Publish '9.0.0-beta.2'
    Start-Sleep 2
    Start-Process "$root\current\nova-app.exe" 'update'
    Assert (WaitLog 'downloaded 9.0.0-beta.2 required=false notes=notes') '读到更新说明'
    Assert (WaitLog 'started 9.0.0-beta.2 failed=false') '更新后自动打开新版'
    Assert ((Installed) -eq '9.0.0-beta.2') '文件已换成新版'
    Assert ((Get-Content "$work\server.log" -Raw) -match 'delta\.nupkg') '只下载了增量包'

    # 跳过一个版本：清单里缺中间的增量包时，要退回完整包。
    Publish '9.0.0-beta.3'
    Publish '9.0.0-beta.4'
    $feed = Get-Content "$work\site\feed\releases.beta.json" -Raw | ConvertFrom-Json
    $feed.Assets = @($feed.Assets | Where-Object { $_.Version -eq '9.0.0-beta.4' })
    $feed | ConvertTo-Json -Depth 5 | Set-Content "$work\site\feed\releases.beta.json"
    Start-Process "$root\current\nova-app.exe" 'update'
    Assert (WaitLog 'started 9.0.0-beta.4 failed=false') '跳过中间版本也能更新'

    # 文件被别的程序占用：旧版要完整保留，并且能照常打开。
    Publish '9.0.0-beta.5' '9.0.0-beta.5'
    Start-Process "$root\current\nova-app.exe" 'update' -Wait
    Assert (WaitLog 'downloaded 9.0.0-beta.5 required=true notes=notes') '低于最低可用版本时要求更新'
    Assert (WaitLog 'started 9.0.0-beta.5 failed=false') '更新到 beta.5'
    Publish '9.0.0-beta.6'
    $package = (Get-ChildItem "$work\site\v9.0.0-beta.6\*full.nupkg").FullName
    Copy-Item $package "$root\packages"
    $package = "$root\packages\$(Split-Path $package -Leaf)"
    $held = [IO.File]::Open("$root\current\nova-app.exe", 'Open', 'Read', 'Read')
    $update = Start-Process "$root\Update.exe" "apply --silent --package `"$package`"" -PassThru
    $update.WaitForExit(90000) | Out-Null
    Write-Host "占用时更新的退出码：$($update.ExitCode)"
    Assert ((Installed) -eq '9.0.0-beta.5') '被占用时保留旧版'
    Assert (WaitLog 'started 9.0.0-beta.5 failed=true') '更新失败后打开旧版，并且知道失败了'
    $held.Close()
    Start-Process "$root\current\nova-app.exe"
    Assert (WaitLog 'started 9.0.0-beta.6 failed=false') '下次启动时自动装上'
} finally {
    Stop-Process $server
}

Start-Process "$root\Update.exe" 'uninstall --silent' -Wait
Assert (!(Test-Path "$root\current")) '已卸载'
Assert ((Get-Content "$env:LOCALAPPDATA\nova-ai\keep.txt") -eq 'chat') '聊天记录还在'
