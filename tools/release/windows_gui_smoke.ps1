# Run on a fresh interactive Windows build agent. Exercise the archived
# application through its public accessibility tree with its ordinary settings.
$ErrorActionPreference = 'Stop'
$evidence = New-Item -Force -ItemType Directory -Path 'gui-evidence'
$timer = [Diagnostics.Stopwatch]::StartNew()
function Write-SmokeEvent([string]$Message) {
    Add-Content -LiteralPath (Join-Path $evidence 'smoke.log') -Value "$($timer.ElapsedMilliseconds) ms  $Message"
}
Write-SmokeEvent "Windows $([Environment]::OSVersion.Version), $([Environment]::ProcessorCount) processors, generated-veriloga-catalog"
if (-not [Environment]::UserInteractive -or [Diagnostics.Process]::GetCurrentProcess().SessionId -eq 0) {
    throw 'No interactive desktop. Windows GUI qualification is unverified.'
}
if ($env:RUST_MIN_STACK) { throw 'Run the packaged checks on the default stack.' }
$archive = @(Get-ChildItem -LiteralPath 'dist' -Filter '*.zip')
if ($archive.Count -ne 1) { throw 'Expected one Windows release archive.' }
$archive = $archive[0]
$digest = (Get-FileHash -LiteralPath $archive.FullName -Algorithm SHA256).Hash
if ($digest -ne ((Get-Content -LiteralPath "$($archive.FullName).sha256" -Raw) -split ' ')[0]) { throw 'Archive digest mismatch.' }
Write-SmokeEvent "$($archive.Name) $digest"
$sandbox = Join-Path ([IO.Path]::GetTempPath()) ("RSpice GUI " + [guid]::NewGuid())
Expand-Archive -LiteralPath $archive.FullName -DestinationPath $sandbox
$root = Join-Path $sandbox $archive.BaseName
$manifest = Get-Content -Raw -LiteralPath (Join-Path $root 'RELEASE-MANIFEST.json') | ConvertFrom-Json
if ($manifest.source.commit -ne $env:EXPECTED_COMMIT -or $manifest.target -ne $env:EXPECTED_TARGET -or $manifest.build.profile -ne 'release') {
    throw 'Unexpected build identity.'
}
$binary = Join-Path $root 'rspice-app.exe'
$expected = ($manifest.files | Where-Object path -eq 'rspice-app.exe').sha256
if ((Get-FileHash -LiteralPath $binary -Algorithm SHA256).Hash -ne $expected) { throw 'Application digest mismatch.' }
Write-SmokeEvent "$($manifest.source.commit) $($manifest.target) $expected"
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes, System.Drawing
$env:APPDATA = (New-Item -ItemType Directory -Path (Join-Path $sandbox 'roaming')).FullName
$env:LOCALAPPDATA = (New-Item -ItemType Directory -Path (Join-Path $sandbox 'local')).FullName
$process = Start-Process -FilePath $binary -WorkingDirectory $sandbox -PassThru -RedirectStandardError (Join-Path $evidence 'stderr.log') -RedirectStandardOutput (Join-Path $evidence 'stdout.log')
function Wait-SmokeControl([string]$Pattern) {
    $until = $timer.Elapsed.TotalSeconds + 60
    do {
        $process.Refresh()
        if ($process.HasExited) { throw "Application exited with $($process.ExitCode) waiting for $Pattern." }
        if ($process.MainWindowHandle -ne [IntPtr]::Zero) {
            $window = [Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
            $nodes = $window.FindAll([Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition)
            foreach ($node in $nodes) {
                if ($node.Current.Name -match $Pattern -and $node.Current.IsEnabled) {
                    Write-SmokeEvent "Found $($node.Current.Name)"
                    return $node
                }
            }
        }
        Start-Sleep -Milliseconds 150
    } while ($timer.Elapsed.TotalSeconds -lt $until)
    throw "No active control for $Pattern."
}
function Invoke-SmokeControl([string]$Pattern) {
    $control = Wait-SmokeControl $Pattern
    $invoke = $null
    if ($control.TryGetCurrentPattern([Windows.Automation.InvokePattern]::Pattern, [ref]$invoke)) {
        $invoke.Invoke()
    } else {
        $control.GetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern).Expand()
    }
}
function Save-SmokeWindow([string]$Name) {
    $window = [Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
    $r = $window.Current.BoundingRectangle
    $bitmap = [Drawing.Bitmap]::new([int]$r.Width,[int]$r.Height)
    $graphics = [Drawing.Graphics]::FromImage($bitmap)
    try {
        $graphics.CopyFromScreen([int]$r.X,[int]$r.Y,0,0,$bitmap.Size)
        $bitmap.Save((Join-Path $evidence "$Name.png"),[Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $graphics.Dispose()
        $bitmap.Dispose()
    }
}
try {
    foreach ($pass in 1..2) {
        Invoke-SmokeControl '^Help$'
        Invoke-SmokeControl '^Examples'
        $null = Wait-SmokeControl '^RC Lowpass Filter'
        if ($pass -eq 1) {
            Save-SmokeWindow 'examples'
            Invoke-SmokeControl '^Cancel$'
        }
    }
    Invoke-SmokeControl '^Open$'
    $null = Wait-SmokeControl 'Active project: RC Lowpass Filter'
    Save-SmokeWindow 'rc'
    Invoke-SmokeControl '^Run$'
    $null = Wait-SmokeControl 'Run [0-9]+ complete'
    Save-SmokeWindow 'completed-run'
    Write-SmokeEvent 'Completed'
} catch {
    Write-SmokeEvent $_.Exception.Message
    if (-not $process.HasExited) {
        try { Save-SmokeWindow 'failure' } catch { Write-SmokeEvent $_.Exception.Message }
    }
    throw
} finally {
    if (-not $process.HasExited) { $process.Kill() }
    $process.Dispose()
}
