# Run on a fresh interactive Windows build agent. Exercise the archived
# application through its public accessibility tree with its ordinary settings.
param([string]$ArchiveDirectory = 'dist')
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
$archive = @(Get-ChildItem -LiteralPath $ArchiveDirectory -Filter '*.zip')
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
function Wait-SmokeControl([string]$Pattern, [Windows.Automation.ControlType]$ControlType) {
    $until = $timer.Elapsed.TotalSeconds + 60
    do {
        $process.Refresh()
        if ($process.HasExited) { throw "Application exited with $($process.ExitCode) waiting for $Pattern." }
        if ($process.MainWindowHandle -ne [IntPtr]::Zero) {
            $window = [Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
            $nodes = $window.FindAll([Windows.Automation.TreeScope]::Descendants, [Windows.Automation.Condition]::TrueCondition)
            foreach ($node in $nodes) {
                if ($node.Current.Name -match $Pattern -and $node.Current.IsEnabled -and
                    (!$ControlType -or $node.Current.ControlType -eq $ControlType)) {
                    Write-SmokeEvent "Found $($node.Current.Name)"
                    return $node
                }
            }
        }
        Start-Sleep -Milliseconds 150
    } while ($timer.Elapsed.TotalSeconds -lt $until)
    if ($nodes) {
        $names = @($nodes | ForEach-Object { $_.Current.Name } | Where-Object { $_ } | Select-Object -First 50)
        Write-SmokeEvent ("Available controls: " + ($names -join ', '))
    }
    throw "No active control for $Pattern."
}
# Read and click only the archived application. A hosted runner may have
# an unrelated first-run screen covering the app and holding foreground.
if (-not ('RSpice.SmokeWindow' -as [type])) {
    Add-Type -Namespace RSpice -Name SmokeWindow -MemberDefinition @'
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint owner);
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    private static extern bool PostMessageW(IntPtr hwnd, uint message, IntPtr key, IntPtr data);
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    private static extern bool ScreenToClient(IntPtr hwnd, ref Point point);
    [System.Runtime.InteropServices.DllImport("user32.dll")]
    public static extern bool PrintWindow(IntPtr hwnd, IntPtr dc, uint flags);
    private struct Point { public int x, y; }
    public static void OpenMenu(IntPtr hwnd, uint pid, int x, int y) {
        uint owner;
        var p = new Point { x = x, y = y };
        if (GetWindowThreadProcessId(hwnd, out owner) == 0 || owner != pid ||
            !ScreenToClient(hwnd, ref p) || p.x < 0 || p.y < 0)
            throw new InvalidOperationException("Invalid application window or menu bounds.");
        var point = new IntPtr((p.y << 16) | p.x);
        // Dispatch the move and both button events together. The real mouse
        // may be outside the application on unattended hosts.
        if (!PostMessageW(hwnd, 0x200, IntPtr.Zero, point) ||
            !PostMessageW(hwnd, 0x201, new IntPtr(1), point) ||
            !PostMessageW(hwnd, 0x202, IntPtr.Zero, point))
            throw new InvalidOperationException("Could not post click to the application.");
    }
'@
}
function Open-SmokeHelpMenu($Control) {
    # AccessKit exposes neither Invoke nor ExpandCollapse on Help.
    $r = $Control.Current.BoundingRectangle
    $type = [Windows.Automation.ControlType]::MenuItem
    $condition = [Windows.Automation.PropertyCondition]::new([Windows.Automation.AutomationElement]::ControlTypeProperty, $type)
    # A modal close or the first paint can discard the posted move. Confirm
    # that the heading actually expanded before invoking any menu item.
    foreach ($offset in 0, 2, -2) {
        $process.Refresh()
        [RSpice.SmokeWindow]::OpenMenu($process.MainWindowHandle, $process.Id, ($r.X + $r.Width/2 + $offset), ($r.Y + $r.Height/2))
        Write-SmokeEvent "Clicked Help at $r (offset $offset)"
        $window = [Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
        $until = $timer.Elapsed.TotalSeconds + 4
        do {
            Start-Sleep -Milliseconds 150
            foreach ($item in $window.FindAll([Windows.Automation.TreeScope]::Descendants, $condition)) {
                if ($item.Current.Name -match '^Examples') { return }
            }
        } while ($timer.Elapsed.TotalSeconds -lt $until)
    }
    throw 'The Help menu did not open.'
}
function Invoke-SmokeControl([string]$Pattern, [switch]$MenuItem) {
    $type = if ($MenuItem) { [Windows.Automation.ControlType]::MenuItem } else { [Windows.Automation.ControlType]::Button }
    $control = Wait-SmokeControl $Pattern $type
    $invoke = $null
    $expand = $null
    if ($control.TryGetCurrentPattern([Windows.Automation.InvokePattern]::Pattern, [ref]$invoke)) {
        $invoke.Invoke()
    } elseif ($control.TryGetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern, [ref]$expand)) {
        $expand.Expand()
    } elseif ($MenuItem -and $control.Current.Name -eq 'Help') {
        Open-SmokeHelpMenu $control
    } else {
        throw "No supported activation pattern for $Pattern."
    }
}
function Save-SmokeWindow([string]$Name) {
    $window = [Windows.Automation.AutomationElement]::FromHandle($process.MainWindowHandle)
    $r = $window.Current.BoundingRectangle
    $bitmap = [Drawing.Bitmap]::new([int]$r.Width,[int]$r.Height)
    $graphics = [Drawing.Graphics]::FromImage($bitmap)
    try {
        $dc = $graphics.GetHdc()
        try {
            if (![RSpice.SmokeWindow]::PrintWindow($process.MainWindowHandle, $dc, 2)) { throw 'Window capture failed.' }
        } finally { $graphics.ReleaseHdc($dc) }
        $bitmap.Save((Join-Path $evidence "$Name.png"),[Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $graphics.Dispose()
        $bitmap.Dispose()
    }
}
try {
    foreach ($pass in 1..2) {
        Invoke-SmokeControl '^Help$' -MenuItem
        Invoke-SmokeControl '^Examples' -MenuItem
        $null = Wait-SmokeControl '^RC Lowpass Filter'
        if ($pass -eq 1) {
            Save-SmokeWindow 'examples'
            Invoke-SmokeControl '^Cancel$'
        }
    }
    Invoke-SmokeControl '^Open$'
    $null = Wait-SmokeControl 'Active project: RC Lowpass Filter'
    Save-SmokeWindow 'rc'
    # The test button's accessible name includes its operating conditions and shortcut.
    Invoke-SmokeControl '^Run(?: the test at .+)?$'
    $null = Wait-SmokeControl 'Run [0-9]+ complete\b'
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
