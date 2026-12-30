# All paths are supplied by the running application. Keep the verified replacement
# and the previous executable on the same volume so File.Replace is transactional.
$ErrorActionPreference = 'Stop'
[Console]::OutputEncoding = [Text.UTF8Encoding]::new($false)
$target = $env:WCA_UPDATE_TARGET
$stage = $env:WCA_UPDATE_DIR
$source = [IO.Path]::Combine($stage, 'new.exe')
$backup = [IO.Path]::Combine($stage, 'previous.exe')
$failed = [IO.Path]::Combine($stage, 'failed.exe')
$parent = [Diagnostics.Process]::GetProcessById([int]$env:WCA_UPDATE_PARENT)
$null = $parent.Handle

function Assert-Package {
    $algorithm = [Security.Cryptography.SHA256]::Create()
    $stream = [IO.File]::OpenRead($source)
    try { $hash = [BitConverter]::ToString($algorithm.ComputeHash($stream)).Replace('-', '') }
    finally { $stream.Dispose(); $algorithm.Dispose() }
    if ($hash -ne $env:WCA_UPDATE_DIGEST -or
        [Diagnostics.FileVersionInfo]::GetVersionInfo($source).ProductVersion -ne $env:WCA_UPDATE_VERSION) {
        throw '更新包版本或校验值不匹配'
    }
}

function Start-Assistant($readyName, $failure) {
    $info = [Diagnostics.ProcessStartInfo]::new()
    $info.FileName = $target
    $info.WorkingDirectory = [IO.Path]::GetDirectoryName($target)
    $info.UseShellExecute = $false
    if ($command -eq 'install-resume') { $info.Arguments = '--resume-service' }
    $info.EnvironmentVariables['WCA_UPDATE_READY'] = $readyName
    $info.EnvironmentVariables['WCA_UPDATE_FAILURE'] = $failure
    [Diagnostics.Process]::Start($info)
}

Assert-Package
[Console]::WriteLine('ready')
$command = [Console]::ReadLine()
if ($command -notin 'install', 'install-resume') { return }
$ready = $null
$newProcess = $null
$parentExited = $false
try {
    $parentExited = $parent.WaitForExit(60000)
    if (-not $parentExited) { throw '等待旧版退出超时' }
    Assert-Package
    $readyName = 'Local\WeComAssistant.Update.' + [Guid]::NewGuid().ToString('N')
    $ready = [Threading.EventWaitHandle]::new($false, [Threading.EventResetMode]::ManualReset, $readyName)
    [IO.File]::Replace($source, $target, $backup)
    $newProcess = Start-Assistant $readyName ''
    $timer = [Diagnostics.Stopwatch]::StartNew()
    while (-not $ready.WaitOne(200)) {
        if ($newProcess.HasExited) { throw '新版启动时退出' }
        if ($timer.Elapsed.TotalSeconds -ge 60) { throw '新版启动超时' }
    }
    # Once the new tray is ready, a cleanup error must never trigger rollback.
    try { [IO.File]::Delete($backup) } catch { }
}
catch {
    $reason = $_.Exception.Message
    try {
        if (-not $parentExited) { throw $reason }
        if ($null -ne $newProcess -and -not $newProcess.HasExited) {
            $newProcess.Kill()
            if (-not $newProcess.WaitForExit(10000)) { throw '无法释放新版文件' }
        }
        if ([IO.File]::Exists($backup)) {
            if ([IO.File]::Exists($target)) {
                [IO.File]::Replace($backup, $target, $failed)
            } else {
                [IO.File]::Move($backup, $target)
            }
        }
        $null = Start-Assistant '' $reason
    }
    catch {
        $null = [Reflection.Assembly]::Load('System.Windows.Forms, Version=4.0.0.0, Culture=neutral, PublicKeyToken=b77a5c561934e089')
        $null = [Windows.Forms.MessageBox]::Show(('更新失败：' + $reason + [Environment]::NewLine + '恢复详情：' + $_.Exception.Message + [Environment]::NewLine + $stage), '企微助手')
    }
}
finally {
    if ($null -ne $ready) { $ready.Dispose() }
    $parent.Dispose()
    if (-not [IO.File]::Exists($backup)) {
        [IO.File]::Delete($source)
        [IO.File]::Delete($failed)
        [IO.Directory]::Delete($stage, $false)
    }
}
