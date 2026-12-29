# Windows smoke check using only the Workbench process launched here.
param([switch]$SplitTest)
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class PreviewWindow {
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr dc, uint flags);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint msg, int key, int flags);
    [DllImport("user32.dll")] public static extern int MapVirtualKeyW(int key, uint mode);
}
"@
function Save-WorkbenchImage($window, $name) {
    $image = [Drawing.Bitmap]::new(1120,720)
    $graphics = [Drawing.Graphics]::FromImage($image)
    try {
        $dc = $graphics.GetHdc()
        try {
            if (![PreviewWindow]::PrintWindow($window,$dc,3)) { throw "PrintWindow failed" }
        } finally { $graphics.ReleaseHdc($dc) }
        $image.Save((Join-Path $PSScriptRoot $name),[Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $graphics.Dispose()
        $image.Dispose()
    }
}
function Send-WorkbenchKey($window, $vk) {
    $scan = [PreviewWindow]::MapVirtualKeyW($vk,0) -shl 16
    [void][PreviewWindow]::PostMessageW($window,256,$vk,($scan -bor 1))
    [void][PreviewWindow]::PostMessageW($window,257,$vk,($scan -bor -1073741823))
}
$fixture = Join-Path $PSScriptRoot 'preview-example.md'
if ($SplitTest) {
    if (!$env:RUSTY_MUX_SOCKET -or $env:PYTHRUST_MUX_BLOCK -or !(Split-Path -Leaf $env:RUSTY_MUX_SOCKET).StartsWith('wh-disposable-')) {
        throw 'Split tests require a disposable local server and no ambient block'
    }
    $fixture = 'examples/native-ui/counter.pyr'
}
$child = Start-Process -FilePath "$PWD/target/debug/pythrust.exe" -ArgumentList 'workbench',('"' + $fixture + '"') -WindowStyle Normal -PassThru
try {
    for ($i=0; $i -lt 100; $i++) {
        $child.Refresh()
        if ($child.HasExited) { throw "Workbench failed to open" }
        if ($child.MainWindowHandle -ne 0) { break }
        Start-Sleep -Milliseconds 100
    }
    $hwnd = $child.MainWindowHandle
    if (!$hwnd) { throw "No Workbench window" }
    Start-Sleep -Milliseconds 1200
    if ($SplitTest) {
        Send-WorkbenchKey $hwnd 112
        Start-Sleep -Seconds 2
        Send-WorkbenchKey $hwnd 113
        foreach ($ch in 'split below'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
        Send-WorkbenchKey $hwnd 13
        Start-Sleep -Seconds 4
        Save-WorkbenchImage $hwnd 'split-windows.png'
        Send-WorkbenchKey $hwnd 123
        Start-Sleep -Seconds 1
        Save-WorkbenchImage $hwnd 'split-focus-windows.png'
        Send-WorkbenchKey $hwnd 113
        foreach ($ch in 'split right'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
        Send-WorkbenchKey $hwnd 13
        Start-Sleep -Seconds 4
        Save-WorkbenchImage $hwnd 'tree-windows.png'
        # Leave the tree, then restore the same server layout from F4.
        Send-WorkbenchKey $hwnd 122
        Start-Sleep -Milliseconds 900
        Send-WorkbenchKey $hwnd 115
        Start-Sleep -Milliseconds 1000
        foreach ($ch in 'restore'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
        Send-WorkbenchKey $hwnd 13
        Start-Sleep -Milliseconds 2200
        Save-WorkbenchImage $hwnd 'tree-restored-windows.png'
        Send-WorkbenchKey $hwnd 113
        foreach ($ch in 'float'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
        Send-WorkbenchKey $hwnd 13
        Start-Sleep -Milliseconds 2400
        Save-WorkbenchImage $hwnd 'float-windows.png'
        Send-WorkbenchKey $hwnd 113
        foreach ($ch in 'share floating'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
        Send-WorkbenchKey $hwnd 13
        Start-Sleep -Milliseconds 3500
        Save-WorkbenchImage $hwnd 'shared-float-windows.png'
        Send-WorkbenchKey $hwnd 123
        Start-Sleep -Milliseconds 800
        Send-WorkbenchKey $hwnd 113
        foreach ($ch in 'share floating'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
        Send-WorkbenchKey $hwnd 13
        Start-Sleep -Milliseconds 3500
        Save-WorkbenchImage $hwnd 'shared-stack-windows.png'
        Send-WorkbenchKey $hwnd 123
        Start-Sleep -Milliseconds 800
        Send-WorkbenchKey $hwnd 113
        foreach ($ch in 'share floating'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
        Send-WorkbenchKey $hwnd 13
        Start-Sleep -Milliseconds 3200
        Save-WorkbenchImage $hwnd 'float-only-windows.png'
        [void]$child.CloseMainWindow()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
        return
    }
    Save-WorkbenchImage $hwnd 'markdown-windows.png'
    $scan = [PreviewWindow]::MapVirtualKeyW(113,0) -shl 16
    [void][PreviewWindow]::PostMessageW($hwnd,256,113,($scan -bor 1))
    [void][PreviewWindow]::PostMessageW($hwnd,257,113,($scan -bor -1073741823))
    foreach ($ch in 'terminal'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
    Start-Sleep -Milliseconds 2400
    Save-WorkbenchImage $hwnd 'commands-windows.png'
    [void]$child.CloseMainWindow()
    if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
} finally {
    if (!$child.HasExited) { $child.Kill(); $child.WaitForExit() }
}
