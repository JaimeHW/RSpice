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
function Open-SmokeHelpMenu($control) {
    # AccessKit exposes expanded state on menu headings, which excludes Invoke.
    # Its Windows provider currently lacks ExpandCollapse. Down opens the
    # focused heading. Post only to this instance, even if foreground changes.
    if (-not ('RSpice.SmokeKeys' -as [type])) {
        Add-Type -Namespace RSpice -Name SmokeKeys -MemberDefinition @'
        [System.Runtime.InteropServices.DllImport("user32.dll")]
        private static extern uint GetWindowThreadProcessId(IntPtr hwnd, out uint owner);
        [System.Runtime.InteropServices.DllImport("user32.dll")]
        private static extern bool PostMessageW(IntPtr hwnd, uint message, IntPtr key, IntPtr data);
        [System.Runtime.InteropServices.DllImport("user32.dll")]
        private static extern bool SetWindowPos(IntPtr hwnd, IntPtr after, int x, int y, int cx, int cy, uint flags);
        [System.Runtime.InteropServices.DllImport("user32.dll")]
        private static extern bool SetForegroundWindow(IntPtr hwnd);
        private static void CheckOwner(IntPtr hwnd, uint pid) {
            uint owner;
            if (GetWindowThreadProcessId(hwnd, out owner) == 0 || owner != pid)
                throw new InvalidOperationException("The application no longer owns the window.");
        }
        public static bool RaiseApp(IntPtr hwnd, uint pid) {
            CheckOwner(hwnd, pid);
            // Limit the change to the disposable app window. Avoid interacting
            // with any other window, including first-run prompts on hosted VMs.
            if (!SetWindowPos(hwnd, new IntPtr(-1), 0, 0, 0, 0, 0x43)) // TOPMOST, SHOWWINDOW, NOMOVE, NOSIZE
                throw new InvalidOperationException("Could not show the packaged application.");
            return SetForegroundWindow(hwnd);
        }
        public static void OpenMenu(IntPtr hwnd, uint pid) {
            CheckOwner(hwnd, pid);
            var down = new IntPtr(0x28); // VK_DOWN, extended scan code 0x50
            if (!PostMessageW(hwnd, 0x100, down, new IntPtr(0x01500001)) ||
                !PostMessageW(hwnd, 0x101, down, new IntPtr(unchecked((int)0xC1500001))))
                throw new InvalidOperationException("Could not post Down to the application.");
        }
'@
    }
    $raised = [RSpice.SmokeKeys]::RaiseApp($process.MainWindowHandle, $process.Id)
    Write-SmokeEvent "Requested application foreground: $raised"
    $control.SetFocus()
    $until = $timer.Elapsed.TotalSeconds + 5
    while (-not $control.Current.HasKeyboardFocus) {
        if ($process.HasExited -or $timer.Elapsed.TotalSeconds -ge $until) { throw 'Help did not receive keyboard focus.' }
        Start-Sleep -Milliseconds 50
    }
    $process.Refresh()
    [RSpice.SmokeKeys]::OpenMenu($process.MainWindowHandle, $process.Id)
    Write-SmokeEvent 'Opened Help using focused Down key'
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
        $graphics.CopyFromScreen([int]$r.X,[int]$r.Y,0,0,$bitmap.Size)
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
