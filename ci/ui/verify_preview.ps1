# Windows smoke check using only the sample or Workbench process launched here.
param([switch]$CurveTest, [switch]$VectorTest, [switch]$ImageTest, [switch]$EmbedTest, [switch]$SavedTest, [switch]$PositionTest, [switch]$PngTest, [switch]$CompareTest, [switch]$WatchTest, [switch]$ReconcileTest, [switch]$LibraryTreeTest, [switch]$RefreshTest, [switch]$LibraryTest, [switch]$StructureTest, [switch]$DeliveryTest, [switch]$VariantTest, [switch]$OverrideTest, [switch]$OverlapTest, [switch]$RenameTest, [switch]$ToolbarTest, [switch]$CaptionTest, [switch]$HeightTest, [switch]$WidthTest, [switch]$SpanTest, [switch]$CollectionTest, [switch]$AdaptiveTest, [switch]$TypeTest, [switch]$SplitTest, [switch]$DesignTest, [switch]$StandaloneTest, [switch]$ColorsTest, [switch]$StackTest, [switch]$BoardsTest, [switch]$TourTest)
$ErrorActionPreference = "Stop"
$adaptiveName = 'adaptive'
if ($OverlapTest) { $StackTest = $true }
if ($RenameTest) { $StackTest = $true; $CollectionTest = $true }
if ($ToolbarTest) { $SpanTest = $true }
if ($CaptionTest) { $SpanTest = $true }
if ($HeightTest) { $SpanTest = $true }
if ($WidthTest) { $SpanTest = $true }
if ($SpanTest) { $CollectionTest = $true }
if ($CollectionTest) {
    $AdaptiveTest = !$StackTest
    $adaptiveName = 'collection'
    if ($SpanTest) { $adaptiveName = 'spans' }
    if ($WidthTest) { $adaptiveName = 'weighted' }
    if ($CaptionTest) { $adaptiveName = 'captions' }
    if ($ToolbarTest) { $adaptiveName = 'toolbar' }
    if ($HeightTest) { $adaptiveName = 'agenda' }
}
Add-Type -AssemblyName System.Drawing
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class PreviewWindow {
    [StructLayout(LayoutKind.Sequential)]
    public struct Bounds { public int left, top, right, bottom; }
    [DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr hwnd, out Bounds rect);
    [DllImport("user32.dll")] public static extern bool MoveWindow(IntPtr hwnd, int x, int y, int width, int height, bool repaint);
    [DllImport("user32.dll")] public static extern bool PrintWindow(IntPtr hwnd, IntPtr dc, uint flags);
    [DllImport("user32.dll")] public static extern bool PostMessageW(IntPtr hwnd, uint msg, int key, int flags);
    [DllImport("user32.dll")] public static extern int MapVirtualKeyW(int key, uint mode);
}
"@
function Save-WorkbenchImage($window, $name) {
    if ($AdaptiveTest -or $OverrideTest -or $CurveTest) {
        $bounds = [PreviewWindow+Bounds]::new()
        if (![PreviewWindow]::GetClientRect($window,[ref]$bounds) -or $bounds.right -lt 240) { throw "Missing sample client area" }
        $image = [Drawing.Bitmap]::new($bounds.right,$bounds.bottom)
    } elseif ($name -eq 'prototype-wide-windows.png') {
        $bounds = [PreviewWindow+Bounds]::new()
        if (![PreviewWindow]::GetClientRect($window,[ref]$bounds) -or $bounds.right -le 480) { throw "Missing enlarged client area" }
        $image = [Drawing.Bitmap]::new($bounds.right,$bounds.bottom)
    } elseif ($StandaloneTest -and ($ColorsTest -or $TypeTest)) {
        $image = [Drawing.Bitmap]::new(480,400)
    } elseif ($StandaloneTest -or $TourTest) {
        $image = [Drawing.Bitmap]::new(480,436)
    } else {
        $image = [Drawing.Bitmap]::new(1120,720)
    }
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
    if (($vk -ge 33 -and $vk -le 40) -or $vk -eq 45 -or $vk -eq 46) { $scan = $scan -bor 0x01000000 }
    [void][PreviewWindow]::PostMessageW($window,256,$vk,($scan -bor 1))
    [void][PreviewWindow]::PostMessageW($window,257,$vk,($scan -bor -1073741823))
}
function Send-PreviewShortcut($window, $vk) {
    $scan = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
    [void][PreviewWindow]::PostMessageW($window,256,17,($scan -bor 1))
    Send-WorkbenchKey $window $vk
    Start-Sleep -Milliseconds 450
    [void][PreviewWindow]::PostMessageW($window,257,17,($scan -bor -1073741823))
    Start-Sleep -Seconds 2
}
if ($VectorTest) { $ImageTest = $true }
if ($ImageTest) { $PngTest = $true }
if ($EmbedTest) {
    if ($StandaloneTest) { $PngTest = $true } else { $SavedTest = $true }
}
if ($SavedTest -or $PositionTest) { $PngTest = $true }
if ($PngTest) { $CompareTest = $true }
$fixture = Join-Path $PSScriptRoot 'preview-example.md'
if ($TypeTest) { $fixture = 'examples/native-ui/typography.pyr' }
if ($ColorsTest) { $fixture = 'examples/native-ui/colors.pyr' }
if ($StackTest) { $fixture = 'examples/native-ui/stacks.pyr' }
if ($StructureTest) { $DeliveryTest = $true }
if ($DeliveryTest) { $VariantTest = $true }
if ($LibraryTreeTest -or $ReconcileTest -or $WatchTest -or $CompareTest) { $RefreshTest = $true }
if ($VariantTest -or $LibraryTest -or $RefreshTest) { $OverrideTest = $true }
if ($OverrideTest) { $fixture = 'examples/native-ui/overrides.pyr'; $StackTest = !$StandaloneTest }
if ($VariantTest) { $fixture = 'examples/native-ui/variants.pyr' }
if ($DeliveryTest) { $fixture = 'examples/native-ui/delivery.pyr' }
if ($StructureTest) { $fixture = 'examples/native-ui/structure.pyr' }
if ($LibraryTest) { $fixture = 'examples/native-ui/library.pyr' }
if ($RefreshTest) { $fixture = 'examples/native-ui/refresh.pyr' }
if ($LibraryTreeTest) { $fixture = 'examples/native-ui/library-tree.pyr' }
if ($ReconcileTest) { $fixture = 'examples/native-ui/reconcile.pyr' }
if ($WatchTest -or $PngTest) {
    $watchDir = New-Item -ItemType Directory -Path (Join-Path "$PWD/.enjoy-logs" ("watch-test-" + [guid]::NewGuid().ToString("N")))
    $watchFile = Join-Path $watchDir.FullName 'linked-cards.pyr'
    $fixture = Join-Path $watchDir.FullName 'refresh.pyr'
    Copy-Item -LiteralPath 'examples/native-ui/linked-cards.pyr' -Destination $watchFile
    Copy-Item -LiteralPath 'examples/native-ui/refresh.pyr' -Destination $fixture
    $watchOriginal = [IO.File]::ReadAllText($watchFile)
    if ($ImageTest) {
        $fixture = Join-Path $watchDir.FullName 'design.pyr'
        if ($VectorTest -and !$StandaloneTest) {
            Copy-Item -LiteralPath 'examples/native-ui/inlet.svg' -Destination (Join-Path $watchDir.FullName 'inlet.svg')
        }
        Copy-Item -LiteralPath 'examples/native-ui/digest-before.png' -Destination (Join-Path $watchDir.FullName 'image.png')
    }
}
if ($CollectionTest) { $fixture = "examples/native-ui/$adaptiveName.pyr" }
if ($BoardsTest) { $fixture = 'examples/native-ui/tour.pyr' }
if ($DesignTest) { $fixture = 'examples/native-ui/setup.pyr' }
if ($SplitTest) {
    if (!$env:RUSTY_MUX_SOCKET -or $env:PYTHRUST_MUX_BLOCK -or !(Split-Path -Leaf $env:RUSTY_MUX_SOCKET).StartsWith('wh-disposable-')) {
        throw 'Split tests require a disposable local server and no ambient block'
    }
    $fixture = 'examples/native-ui/counter.pyr'
}
$arguments = @('workbench')
if ($CurveTest) {
    $arguments = @('run')
    $fixture = 'examples/native-ui/curves.pyr'
}
if ($AdaptiveTest) {
    $fixture = "examples/native-ui/$adaptiveName.pyr"
    $arguments = @('run')
}
if ($DesignTest -or $TypeTest -or $ColorsTest -or $StackTest -or $BoardsTest) { $arguments += '--design' }
$arguments += ('"' + $fixture + '"')
if ($CurveTest -and $StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/curves.exe" -WindowStyle Normal -PassThru
} elseif ($VectorTest -and $StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/vectors.exe" -WorkingDirectory $watchDir.FullName -WindowStyle Normal -PassThru
} elseif ($ImageTest -and $StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/images.exe" -WorkingDirectory $watchDir.FullName -WindowStyle Normal -PassThru
} elseif ($CompareTest -and $StandaloneTest) {
    $compareLaunch = @{}
    if ($PngTest) { $compareLaunch.WorkingDirectory = $watchDir.FullName }
    $child = Start-Process -FilePath "$PWD/examples/native-ui/compare.exe" -WindowStyle Normal -PassThru @compareLaunch -RedirectStandardError "$PWD/.enjoy-logs/compare-errors-$PID.log"
} elseif ($ReconcileTest -and $StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/reconcile.exe" -WindowStyle Normal -PassThru
} elseif ($LibraryTreeTest -and $StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/library-tree.exe" -WindowStyle Normal -PassThru
} elseif ($RefreshTest -and $StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/refresh.exe" -WindowStyle Normal -PassThru
} elseif ($StructureTest -and $StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/structure.exe" -WindowStyle Normal -PassThru
} elseif ($DeliveryTest -and $StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/delivery.exe" -WindowStyle Normal -PassThru
} elseif ($VariantTest -and $StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/variants.exe" -WindowStyle Normal -PassThru
} elseif ($OverrideTest -and $StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/overrides.exe" -WindowStyle Normal -PassThru
} elseif ($AdaptiveTest -and $StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/$adaptiveName.exe" -WindowStyle Normal -PassThru
} elseif ($TourTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/tour.exe" -WindowStyle Normal -PassThru
} elseif ($StandaloneTest -and $TypeTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/typography.exe" -WindowStyle Normal -PassThru
} elseif ($StandaloneTest -and $ColorsTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/colors.exe" -WindowStyle Normal -PassThru
} elseif ($StandaloneTest) {
    $child = Start-Process -FilePath "$PWD/examples/native-ui/setup.exe" -WindowStyle Normal -PassThru
} else {
    $compiler = "$PWD/target/debug/pythrust.exe"
    if ($env:CARGO_TARGET_DIR) { $compiler = Join-Path $env:CARGO_TARGET_DIR 'debug/pythrust.exe' }
    $launch = @{}
    if ($PngTest) { $launch.RedirectStandardError = "$PWD/.enjoy-logs/png-errors-$PID.log" }
    if ($TypeTest) { $launch.RedirectStandardError = "$PWD/.enjoy-logs/type-window-stderr-$PID.log" }
    $child = Start-Process -FilePath $compiler -ArgumentList $arguments -WindowStyle Normal -PassThru @launch
}
try {
    $titlePattern = '*Workbench*'
    if ($StandaloneTest -or $AdaptiveTest) { $titlePattern = '*Layout*' }
    for ($i=0; $i -lt 900; $i++) {
        $child.Refresh()
        if ($child.HasExited) { throw "Workbench failed to open ($($child.ExitCode))" }
        if ($child.MainWindowHandle -ne 0 -and (!($TypeTest -or $AdaptiveTest -or $CollectionTest -or ($CompareTest -and $StandaloneTest)) -or $child.MainWindowTitle -like $titlePattern)) { break }
        Start-Sleep -Milliseconds 100
    }
    $hwnd = $child.MainWindowHandle
    if (!$hwnd) { throw "No Workbench window" }
    if ($TypeTest -or $AdaptiveTest -or $CollectionTest) {
        Write-Output "Sample window $hwnd  $($child.MainWindowTitle)"
        if ($child.MainWindowTitle -notlike $titlePattern) { throw "Waiting for the Designer window timed out" }
    }
    Start-Sleep -Milliseconds 1200
    if ($CurveTest) {
        $mode = 'interpreted'
        if ($StandaloneTest) { $mode = 'native' }
        if ($child.MainWindowTitle -notlike '*Curve studio*') { throw 'Curve studio window did not open' }
        Save-WorkbenchImage $hwnd "curves-$mode-windows.png"
        Send-WorkbenchKey $hwnd 46
        Start-Sleep -Seconds 1
        Save-WorkbenchImage $hwnd "curves-$mode-removed-windows.png"
        [void]$child.CloseMainWindow()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Curve studio failed to close" }
        return
    }
    if ($AdaptiveTest) {
        $mode = 'interpreted'
        if ($StandaloneTest) { $mode = 'native' }
        Save-WorkbenchImage $hwnd "$adaptiveName-$mode-start.png"
        foreach ($width in @(760, 392)) {
            $outerHeight = 504
            if ($HeightTest) {
                $outerHeight = 392
                if ($width -eq 760) { $outerHeight = 600 }
            }
            if (![PreviewWindow]::MoveWindow($hwnd,80,80,$width,$outerHeight,$true)) { throw "Resize failed" }
            Start-Sleep -Milliseconds 1600
            Save-WorkbenchImage $hwnd "$adaptiveName-$mode-$width.png"
        }
        Send-WorkbenchKey $hwnd 27
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected adaptive sample exit" }
        return
    }
    if ($TourTest) {
        Save-WorkbenchImage $hwnd 'tour-first-windows.png'
        Send-WorkbenchKey $hwnd 9
        Start-Sleep -Milliseconds 250
        Send-WorkbenchKey $hwnd 13
        Start-Sleep -Milliseconds 900
        Save-WorkbenchImage $hwnd 'tour-last-windows.png'
        Send-WorkbenchKey $hwnd 27
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected prototype exit" }
        return
    }
    if ($BoardsTest) {
        Start-Sleep -Seconds 2
        $scanControl = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
        [void][PreviewWindow]::PostMessageW($hwnd,256,17,($scanControl -bor 1))
        Send-WorkbenchKey $hwnd 66
        [void][PreviewWindow]::PostMessageW($hwnd,257,17,($scanControl -bor -1073741823))
        Start-Sleep -Seconds 1
        Send-WorkbenchKey $hwnd 8
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-boards-windows.png'
        Send-WorkbenchKey $hwnd 35
        Start-Sleep -Seconds 3
        Save-WorkbenchImage $hwnd 'designer-boards-end-windows.png'
        Send-WorkbenchKey $hwnd 27
        Start-Sleep -Milliseconds 600
        [void]$child.CloseMainWindow()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
        return
    }
    if ($StandaloneTest -and $TypeTest) {
        Save-WorkbenchImage $hwnd 'typography-standalone-windows.png'
        Send-WorkbenchKey $hwnd 27
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected typography sample exit" }
        return
    }
    if ($StandaloneTest -and $ColorsTest) {
        Save-WorkbenchImage $hwnd 'colors-standalone-windows.png'
        Send-WorkbenchKey $hwnd 27
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected colors sample exit" }
        return
    }
    if ($TypeTest) {
        Start-Sleep -Seconds 12
        if ($child.HasExited) { throw "Designer exited early with code $($child.ExitCode)" }
        $child.Refresh()
        $hwnd = $child.MainWindowHandle
        Write-Output "Rendering $hwnd  $($child.MainWindowTitle)"
        Save-WorkbenchImage $hwnd 'designer-typography-windows.png'
        $scanControl = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
        [void][PreviewWindow]::PostMessageW($hwnd,256,17,($scanControl -bor 1))
        Send-WorkbenchKey $hwnd 73
        [void][PreviewWindow]::PostMessageW($hwnd,257,17,($scanControl -bor -1073741823))
        Start-Sleep -Seconds 8
        Save-WorkbenchImage $hwnd 'designer-type-editor-windows.png'
        Send-WorkbenchKey $hwnd 27
        Start-Sleep -Milliseconds 800
        Send-WorkbenchKey $hwnd 13
        Start-Sleep -Seconds 3
        Save-WorkbenchImage $hwnd 'designer-paragraph-windows.png'
        Send-WorkbenchKey $hwnd 27
        Start-Sleep -Milliseconds 600
        [void]$child.CloseMainWindow()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
        return
    }
    if ($ColorsTest) {
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-dark-windows.png'
        Send-WorkbenchKey $hwnd 114
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-colors-windows.png'
        Send-WorkbenchKey $hwnd 27
        Start-Sleep -Milliseconds 600
        [void]$child.CloseMainWindow()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
        return
    }
    if ($OverrideTest) {
        Start-Sleep -Seconds 3
        if ($VectorTest) {
            if ($StandaloneTest) {
                Save-WorkbenchImage $hwnd 'vectors-native-windows.png'
            } else {
                if ($fixture -ne (Join-Path $watchDir.FullName 'design.pyr')) { throw 'VectorTest requires its isolated fixture' }
                Send-PreviewShortcut $hwnd 57
                foreach ($ch in 'inlet.svg'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
                Start-Sleep -Seconds 1
                Send-WorkbenchKey $hwnd 13
                Start-Sleep -Seconds 3
                Save-WorkbenchImage $hwnd 'designer-svg-windows.png'
                Send-PreviewShortcut $hwnd 54
                Send-WorkbenchKey $hwnd 34
                Start-Sleep -Milliseconds 700
                Send-WorkbenchKey $hwnd 9
                foreach ($ch in '#FFF482'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
                Send-WorkbenchKey $hwnd 9
                Start-Sleep -Seconds 2
                Save-WorkbenchImage $hwnd 'designer-shapes-windows.png'
                for ($n = 0; $n -lt 5; $n++) { Send-WorkbenchKey $hwnd 33; Start-Sleep -Milliseconds 350 }
                Send-PreviewShortcut $hwnd 53
                Send-WorkbenchKey $hwnd 9
                for ($n = 0; $n -lt 25; $n++) { Send-WorkbenchKey $hwnd 38; Start-Sleep -Milliseconds 100 }
                Start-Sleep -Seconds 2
                Save-WorkbenchImage $hwnd 'designer-points-windows.png'
                foreach ($key in @(45,46,45)) { Send-WorkbenchKey $hwnd $key; Start-Sleep -Milliseconds 800 }
                Save-WorkbenchImage $hwnd 'designer-anchor-windows.png'
                Send-WorkbenchKey $hwnd 13
                Start-Sleep -Seconds 2
                Send-PreviewShortcut $hwnd 55
                [void][PreviewWindow]::PostMessageW($hwnd,258,49,1)
                Start-Sleep -Seconds 2
                Save-WorkbenchImage $hwnd 'designer-svg-crop-windows.png'
                Send-WorkbenchKey $hwnd 13
                Start-Sleep -Seconds 2
                Send-PreviewShortcut $hwnd 83
                Start-Sleep -Seconds 3
                $savedVector = [IO.File]::ReadAllText($fixture)
                if ($savedVector -notmatch '\|inlet\.svg\|~c108,0,208,208\|~isvg:([A-Za-z0-9+/=]+)') { throw 'Vector crop not saved' }
                $editedXml = [Text.Encoding]::UTF8.GetString([Convert]::FromBase64String($Matches[1]))
                if (!$editedXml.Contains('Q 29 154.5 55.75 156.25Q 82.5 158 107 180') -or !$editedXml.Contains('#FFF482')) { throw 'Vector point or fill edit not saved' }
                Send-PreviewShortcut $hwnd 51
                Save-WorkbenchImage $hwnd 'designer-oval-windows.png'
                Send-PreviewShortcut $hwnd 83
                if (![IO.File]::ReadAllText($fixture).Contains('|Ellipse|~isvg:')) { throw 'New ellipse not saved' }
                Send-PreviewShortcut $hwnd 54
                Send-PreviewShortcut $hwnd 53
                Save-WorkbenchImage $hwnd 'designer-oval-points-windows.png'
                Send-WorkbenchKey $hwnd 27
            }
        } elseif ($ImageTest) {
            if ($StandaloneTest) {
                Save-WorkbenchImage $hwnd 'images-native-windows.png'
            } else {
                if ($fixture -ne (Join-Path $watchDir.FullName 'design.pyr')) { throw 'ImageTest needs its isolated fixture' }
                Send-PreviewShortcut $hwnd 57
                Save-WorkbenchImage $hwnd 'designer-image-dialog-windows.png'
                Send-WorkbenchKey $hwnd 13
                Start-Sleep -Seconds 3
                Save-WorkbenchImage $hwnd 'designer-image-windows.png'
                Send-PreviewShortcut $hwnd 55
                [void][PreviewWindow]::PostMessageW($hwnd,258,51,1)
                Start-Sleep -Seconds 2
                Save-WorkbenchImage $hwnd 'designer-crop-windows.png'
                Send-WorkbenchKey $hwnd 13
                Start-Sleep -Seconds 2
                Save-WorkbenchImage $hwnd 'designer-cropped-windows.png'
                Send-PreviewShortcut $hwnd 83
                Start-Sleep -Seconds 3
                if (![IO.File]::ReadAllText($fixture).Contains('|Image|19|16|441|368|0|0|image.png|~c0,65,480,270|~iiVBOR')) { throw 'Image not saved in design' }
            }
        } elseif ($SavedTest) {
            if ($StandaloneTest -or $fixture -ne (Join-Path $watchDir.FullName 'refresh.pyr')) { throw 'SavedTest requires its isolated Designer fixture' }
            Send-PreviewShortcut $hwnd 77
            Send-PreviewShortcut $hwnd 56
            Send-PreviewShortcut $hwnd 13
            Send-PreviewShortcut $hwnd 32
            foreach ($key in @(39,34,13)) { Send-WorkbenchKey $hwnd $key; Start-Sleep -Milliseconds 700 }
            Send-PreviewShortcut $hwnd 77
            Send-PreviewShortcut $hwnd 56
            if ($EmbedTest) { Send-PreviewShortcut $hwnd 69 }
            foreach ($ch in 'Split review'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
            Start-Sleep -Seconds 2
            Send-PreviewShortcut $hwnd 13
            Send-PreviewShortcut $hwnd 83
            Start-Sleep -Seconds 3
            Save-WorkbenchImage $hwnd 'designer-saved-check-windows.png'
            $saved = [IO.File]::ReadAllText($fixture)
            $second = '# reference Split review|Artboard 1.png|1|0|99|2|50'
            if ($EmbedTest) { $second = '# reference Split review|snapshot.png|1|0|99|2|50|iVBOR' }
            if (!$saved.Contains('# reference Artboard 1|Artboard 1.png|0|0|100|1|50') -or !$saved.Contains($second)) {
                throw "Missing comparison settings in temporary design $fixture"
            }
            [void]$child.CloseMainWindow()
            if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
            if ($EmbedTest) {
                $portable = New-Item -ItemType Directory -Path (Join-Path $watchDir.FullName 'portable')
                Copy-Item -LiteralPath $fixture -Destination $portable.FullName
                $fixture = Join-Path $portable.FullName 'refresh.pyr'
                $arguments = @('workbench','--design',('"' + $fixture + '"'))
            }
            $child = Start-Process -FilePath $compiler -ArgumentList $arguments -WindowStyle Normal -PassThru
            for ($i=0; $i -lt 900; $i++) {
                $child.Refresh()
                if ($child.HasExited) { throw "Could not reopen saved design" }
                if ($child.MainWindowHandle -ne 0 -and $child.MainWindowTitle -like '*Workbench*') { break }
                Start-Sleep -Milliseconds 100
            }
            $hwnd = $child.MainWindowHandle
            if (!$hwnd) { throw "No reopened design" }
            Start-Sleep -Seconds 3
            Send-PreviewShortcut $hwnd 39
            Send-PreviewShortcut $hwnd 56
            Send-WorkbenchKey $hwnd 40
            Start-Sleep -Seconds 2
            if ($EmbedTest) { Save-WorkbenchImage $hwnd 'designer-embedded-windows.png' }
            else { Save-WorkbenchImage $hwnd 'designer-saved-windows.png' }
            Send-WorkbenchKey $hwnd 13
            Start-Sleep -Seconds 3
            if ($EmbedTest) {
                Save-WorkbenchImage $hwnd 'designer-embedded-open-windows.png'
                Send-PreviewShortcut $hwnd 78
                Send-WorkbenchKey $hwnd 9
                Start-Sleep -Seconds 1
                Send-WorkbenchKey $hwnd 13
                Start-Sleep -Seconds 3
                $copy = Get-FileHash -LiteralPath (Join-Path $portable.FullName 'reference.png')
                $original = Get-FileHash -LiteralPath (Join-Path $watchDir.FullName 'Artboard 1.png')
                if ($copy.Hash -ne $original.Hash) { throw 'Reopened embedded PNG differs from original' }
            } else { Save-WorkbenchImage $hwnd 'designer-saved-open-windows.png' }
            Write-Output "Verified references in $fixture"
        } elseif ($PngTest) {
            if ($StandaloneTest) {
                if ($PositionTest) {
                    Send-WorkbenchKey $hwnd 40
                    Start-Sleep -Seconds 1
                    Send-WorkbenchKey $hwnd 34
                    Start-Sleep -Seconds 1
                    Save-WorkbenchImage $hwnd 'compare-position-native-windows.png'
                }
                Send-PreviewShortcut $hwnd 83
                Send-PreviewShortcut $hwnd 79
                if ($EmbedTest) {
                    Send-PreviewShortcut $hwnd 69
                    Save-WorkbenchImage $hwnd 'compare-native-embedded-windows.png'
                } else { Save-WorkbenchImage $hwnd 'compare-native-png-windows.png' }
            } else {
                if ($child.HasExited) { throw "Designer exited before the PNG check" }
                Send-PreviewShortcut $hwnd 78
                Send-WorkbenchKey $hwnd 13
                Start-Sleep -Seconds 3
                Send-PreviewShortcut $hwnd 77
                Send-PreviewShortcut $hwnd 78
                Send-WorkbenchKey $hwnd 9
                Start-Sleep -Seconds 2
                Save-WorkbenchImage $hwnd 'designer-png-windows.png'
                Send-WorkbenchKey $hwnd 13
                Start-Sleep -Seconds 3
                Send-PreviewShortcut $hwnd 39
                Send-PreviewShortcut $hwnd 78
                foreach ($key in @(9,9,13)) { Send-WorkbenchKey $hwnd $key; Start-Sleep -Milliseconds 700 }
                Start-Sleep -Seconds 3
                if ($PositionTest) {
                    Send-PreviewShortcut $hwnd 32
                    foreach ($key in @(39,34,34,34,34,34)) { Send-WorkbenchKey $hwnd $key; Start-Sleep -Milliseconds 500 }
                    Start-Sleep -Seconds 2
                    Save-WorkbenchImage $hwnd 'designer-position-windows.png'
                    Send-WorkbenchKey $hwnd 13
                    Start-Sleep -Seconds 2
                }
                Send-PreviewShortcut $hwnd 77
                Send-PreviewShortcut $hwnd 77
                Send-PreviewShortcut $hwnd 78
                foreach ($key in @(9,9,9,13)) { Send-WorkbenchKey $hwnd $key; Start-Sleep -Milliseconds 700 }
                Start-Sleep -Seconds 3
                Save-WorkbenchImage $hwnd 'designer-png-result-windows.png'
                $boardHash = Get-FileHash -LiteralPath (Join-Path $watchDir.FullName 'artboard-1.png')
                $refHash = Get-FileHash -LiteralPath (Join-Path $watchDir.FullName 'reference.png')
                if ($boardHash.Hash -ne $refHash.Hash) { throw 'Snapshot differs from exported board' }
            }
            $outputPath = Join-Path $watchDir.FullName 'comparison.png'
            $result = [Drawing.Bitmap]::new($outputPath)
            try {
                $expected = 400
                if ($StandaloneTest) { $expected = 248 }
                if ($result.Width -ne 480 -or $result.Height -ne $expected) { throw 'Unexpected comparison dimensions' }
                if ($PositionTest -and $result.GetPixel(0,0).G -ne 34) { throw 'Expected uncovered edge in exported difference' }
                Write-Output "Verified $outputPath"
            } finally { $result.Dispose() }
        } elseif ($CompareTest -and $StandaloneTest) {
            Save-WorkbenchImage $hwnd 'compare-native-windows.png'
            foreach ($key in @(9,13)) { Send-WorkbenchKey $hwnd $key }
            Start-Sleep -Seconds 1
            Save-WorkbenchImage $hwnd 'compare-native-restored-windows.png'
            foreach ($key in @(13,9,13)) { Send-WorkbenchKey $hwnd $key }
            Start-Sleep -Seconds 1
            Save-WorkbenchImage $hwnd 'compare-native-overlay-windows.png'
            foreach ($key in @(9,13)) { Send-WorkbenchKey $hwnd $key }
            Start-Sleep -Seconds 1
            Save-WorkbenchImage $hwnd 'compare-native-split-windows.png'
        } elseif ($CompareTest) {
            $ctrlScan = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
            foreach ($key in @(77,39,77,77)) {
                [void][PreviewWindow]::PostMessageW($hwnd,256,17,($ctrlScan -bor 1))
                Send-WorkbenchKey $hwnd $key
                Start-Sleep -Milliseconds 700
                [void][PreviewWindow]::PostMessageW($hwnd,257,17,($ctrlScan -bor -1073741823))
                Start-Sleep -Seconds 2
                if ($key -eq 39) { Save-WorkbenchImage $hwnd 'designer-overlay-windows.png' }
            }
            Save-WorkbenchImage $hwnd 'designer-difference-windows.png'
        } elseif ($WatchTest) {
            [IO.File]::WriteAllText($watchFile, $watchOriginal.Replace('Monday at 9 AM','Tuesday at 10 AM'))
            Start-Sleep -Seconds 6
            Save-WorkbenchImage $hwnd 'designer-watch-badge-windows.png'
            $ctrlScan = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
            [void][PreviewWindow]::PostMessageW($hwnd,256,17,($ctrlScan -bor 1))
            Send-WorkbenchKey $hwnd 87
            Start-Sleep -Milliseconds 700
            [void][PreviewWindow]::PostMessageW($hwnd,257,17,($ctrlScan -bor -1073741823))
            Start-Sleep -Seconds 2
            Save-WorkbenchImage $hwnd 'designer-watch-windows.png'
            Send-WorkbenchKey $hwnd 13
            Start-Sleep -Seconds 4
            Save-WorkbenchImage $hwnd 'designer-watch-review-windows.png'
            [IO.File]::WriteAllText($watchFile, $watchOriginal.Replace('Monday at 9 AM','Wednesday at 11 AM'))
            Send-WorkbenchKey $hwnd 13
            Start-Sleep -Seconds 3
            Save-WorkbenchImage $hwnd 'designer-watch-conflict-windows.png'
        } elseif ($RefreshTest -and $StandaloneTest) {
            if ($ReconcileTest) { Save-WorkbenchImage $hwnd 'reconcile-native-windows.png' }
            elseif ($LibraryTreeTest) { Save-WorkbenchImage $hwnd 'library-tree-native-windows.png' }
            else { Save-WorkbenchImage $hwnd 'refresh-native-windows.png' }
        } elseif ($RefreshTest) {
            Send-WorkbenchKey $hwnd 9
            Start-Sleep -Seconds 1
            $ctrlScan = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
            [void][PreviewWindow]::PostMessageW($hwnd,256,17,($ctrlScan -bor 1))
            Send-WorkbenchKey $hwnd 13
            Start-Sleep -Milliseconds 700
            [void][PreviewWindow]::PostMessageW($hwnd,257,17,($ctrlScan -bor -1073741823))
            Start-Sleep -Seconds 4
            if ($ReconcileTest) {
                Send-WorkbenchKey $hwnd 46
                Start-Sleep -Seconds 4
                Save-WorkbenchImage $hwnd 'designer-reconcile-review-windows.png'
            } elseif ($LibraryTreeTest) {
                Send-WorkbenchKey $hwnd 32
                Start-Sleep -Seconds 4
                Save-WorkbenchImage $hwnd 'designer-library-tree-review-windows.png'
            } else { Save-WorkbenchImage $hwnd 'designer-refresh-review-windows.png' }
            Send-WorkbenchKey $hwnd 13
            Start-Sleep -Seconds 3
            if ($ReconcileTest) { Save-WorkbenchImage $hwnd 'designer-reconcile-windows.png' }
            elseif ($LibraryTreeTest) { Save-WorkbenchImage $hwnd 'designer-library-tree-windows.png' }
            else { Save-WorkbenchImage $hwnd 'designer-refresh-windows.png' }
            [void][PreviewWindow]::PostMessageW($hwnd,256,17,($ctrlScan -bor 1))
            Send-WorkbenchKey $hwnd 90
            Start-Sleep -Milliseconds 700
            [void][PreviewWindow]::PostMessageW($hwnd,257,17,($ctrlScan -bor -1073741823))
            Start-Sleep -Seconds 2
        } elseif ($LibraryTest) {
            $ctrlScan = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
            [void][PreviewWindow]::PostMessageW($hwnd,256,17,($ctrlScan -bor 1))
            Send-WorkbenchKey $hwnd 80
            Start-Sleep -Milliseconds 700
            [void][PreviewWindow]::PostMessageW($hwnd,257,17,($ctrlScan -bor -1073741823))
            Start-Sleep -Seconds 1
            foreach ($ch in 'linked-cards.pyr'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
            Start-Sleep -Seconds 2
            Send-WorkbenchKey $hwnd 13
            Start-Sleep -Seconds 3
            Save-WorkbenchImage $hwnd 'designer-library-picker-windows.png'
            Send-WorkbenchKey $hwnd 13
            Start-Sleep -Seconds 3
            Save-WorkbenchImage $hwnd 'designer-library-windows.png'
            [void][PreviewWindow]::PostMessageW($hwnd,256,17,($ctrlScan -bor 1))
            Send-WorkbenchKey $hwnd 90
            Start-Sleep -Milliseconds 700
            [void][PreviewWindow]::PostMessageW($hwnd,257,17,($ctrlScan -bor -1073741823))
            Start-Sleep -Seconds 2
        } elseif ($StandaloneTest -and $StructureTest) {
            Save-WorkbenchImage $hwnd 'structure-native-windows.png'
        } elseif ($StandaloneTest -and $DeliveryTest) {
            Save-WorkbenchImage $hwnd 'delivery-native-windows.png'
            Send-WorkbenchKey $hwnd 9
            Send-WorkbenchKey $hwnd 9
            Send-WorkbenchKey $hwnd 13
            Start-Sleep -Seconds 2
            Save-WorkbenchImage $hwnd 'delivery-express-native-windows.png'
        } elseif ($StandaloneTest -and $VariantTest) {
            Save-WorkbenchImage $hwnd 'variants-native-windows.png'
        } elseif ($StandaloneTest) {
            Save-WorkbenchImage $hwnd 'override-local-windows.png'
            Send-WorkbenchKey $hwnd 9
            Send-WorkbenchKey $hwnd 9
            Send-WorkbenchKey $hwnd 13
            Start-Sleep -Seconds 2
            Save-WorkbenchImage $hwnd 'override-shared-windows.png'
        } else {
            if ($DeliveryTest) {
                Send-WorkbenchKey $hwnd 9
                Start-Sleep -Seconds 2
                if (!$StructureTest) { Save-WorkbenchImage $hwnd 'designer-delivery-windows.png' }
            }
            $ctrlScan = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
            [void][PreviewWindow]::PostMessageW($hwnd,256,17,($ctrlScan -bor 1))
            Send-WorkbenchKey $hwnd 85
            Start-Sleep -Milliseconds 700
            [void][PreviewWindow]::PostMessageW($hwnd,257,17,($ctrlScan -bor -1073741823))
            Start-Sleep -Seconds 2
            if ($VariantTest) {
                if ($StructureTest) {
                    Send-WorkbenchKey $hwnd 37
                    Start-Sleep -Seconds 4
                    Save-WorkbenchImage $hwnd 'designer-sync-windows.png'
                } else {
                    Send-WorkbenchKey $hwnd 39
                    Start-Sleep -Seconds 2
                    Send-WorkbenchKey $hwnd 40
                    Start-Sleep -Seconds 2
                    if ($DeliveryTest) { Save-WorkbenchImage $hwnd 'designer-delivery-picker-windows.png' }
                    else { Save-WorkbenchImage $hwnd 'designer-variants-windows.png' }
                }
                Send-WorkbenchKey $hwnd 13
                Start-Sleep -Seconds 2
                if ($StructureTest) { Save-WorkbenchImage $hwnd 'designer-structure-windows.png' }
                elseif ($DeliveryTest) { Save-WorkbenchImage $hwnd 'designer-express-windows.png' }
                else { Save-WorkbenchImage $hwnd 'designer-priority-windows.png' }
                [void][PreviewWindow]::PostMessageW($hwnd,256,17,($ctrlScan -bor 1))
                Send-WorkbenchKey $hwnd 90
                Start-Sleep -Milliseconds 700
                [void][PreviewWindow]::PostMessageW($hwnd,257,17,($ctrlScan -bor -1073741823))
                Start-Sleep -Seconds 2
            } else {
                Save-WorkbenchImage $hwnd 'designer-overrides-windows.png'
            }
            Send-WorkbenchKey $hwnd 27
            Start-Sleep -Milliseconds 600
        }
        [void]$child.CloseMainWindow()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
        return
    }
    if ($OverlapTest) {
        Start-Sleep -Seconds 3
        $ctrlScan = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
        [void][PreviewWindow]::PostMessageW($hwnd,256,17,($ctrlScan -bor 1))
        Send-WorkbenchKey $hwnd 74
        Start-Sleep -Milliseconds 700
        [void][PreviewWindow]::PostMessageW($hwnd,257,17,($ctrlScan -bor -1073741823))
        Send-WorkbenchKey $hwnd 40
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-overlap-windows.png'
        Send-WorkbenchKey $hwnd 13
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-underlying-windows.png'
        [void]$child.CloseMainWindow()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
        return
    }
    if ($RenameTest) {
        Start-Sleep -Seconds 3
        $shiftScan = [PreviewWindow]::MapVirtualKeyW(16,0) -shl 16
        [void][PreviewWindow]::PostMessageW($hwnd,256,16,($shiftScan -bor 1))
        foreach ($step in 1..5) { Send-WorkbenchKey $hwnd 40 }
        [void][PreviewWindow]::PostMessageW($hwnd,257,16,($shiftScan -bor -1073741823))
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-range-windows.png'
        $ctrlScan = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
        [void][PreviewWindow]::PostMessageW($hwnd,256,17,($ctrlScan -bor 1))
        Send-WorkbenchKey $hwnd 82
        # Allow the window to process the translated character before Ctrl-up.
        Start-Sleep -Milliseconds 700
        [void][PreviewWindow]::PostMessageW($hwnd,257,17,($ctrlScan -bor -1073741823))
        Start-Sleep -Milliseconds 800
        foreach ($ch in 'Print ## / {name}'.ToCharArray()) { [void][PreviewWindow]::PostMessageW($hwnd,258,[int]$ch,1) }
        Start-Sleep -Seconds 3
        Save-WorkbenchImage $hwnd 'designer-rename-windows.png'
        Send-WorkbenchKey $hwnd 27
        Start-Sleep -Seconds 1
        [void]$child.CloseMainWindow()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
        return
    }
    if ($StackTest -and $CollectionTest) {
        Start-Sleep -Seconds 3
        if ($HeightTest) {
            # F12 selects the parent of the initially selected heading.
            Send-WorkbenchKey $hwnd 123
            Start-Sleep -Milliseconds 800
        }
        if ($SpanTest -and !$ToolbarTest) { Send-WorkbenchKey $hwnd 122 } else { Send-WorkbenchKey $hwnd 123 }
        Start-Sleep -Seconds 3
        if ($SpanTest) { Save-WorkbenchImage $hwnd "designer-$adaptiveName-windows.png" }
        else { Save-WorkbenchImage $hwnd 'designer-grid-windows.png' }
        [void]$child.CloseMainWindow()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
        return
    }
    if ($StackTest) {
        Send-WorkbenchKey $hwnd 123
        Start-Sleep -Seconds 3
        Save-WorkbenchImage $hwnd 'designer-stacks-windows.png'
        $scanControl = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
        [void][PreviewWindow]::PostMessageW($hwnd,256,17,($scanControl -bor 1))
        Send-WorkbenchKey $hwnd 70
        [void][PreviewWindow]::PostMessageW($hwnd,257,17,($scanControl -bor -1073741823))
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-layers-windows.png'
        Send-WorkbenchKey $hwnd 27
        Start-Sleep -Milliseconds 500
        [void]$child.CloseMainWindow()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
        return
    }
    if ($StandaloneTest) {
        Save-WorkbenchImage $hwnd 'prototype-first-windows.png'
        foreach ($key in @(9,9,9,13)) {
            Send-WorkbenchKey $hwnd $key
            Start-Sleep -Milliseconds 200
        }
        Start-Sleep -Milliseconds 800
        Save-WorkbenchImage $hwnd 'prototype-next-windows.png'
        if (![PreviewWindow]::MoveWindow($hwnd,80,80,760,600,$true)) { throw "Resize failed" }
        Start-Sleep -Milliseconds 1000
        Save-WorkbenchImage $hwnd 'prototype-wide-windows.png'
        Send-WorkbenchKey $hwnd 27
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected prototype exit" }
        return
    }
    if ($DesignTest) {
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-windows.png'
        Send-WorkbenchKey $hwnd 115
        Start-Sleep -Seconds 3
        Save-WorkbenchImage $hwnd 'designer-canvas-windows.png'
        Send-WorkbenchKey $hwnd 115
        Start-Sleep -Seconds 1
        Send-WorkbenchKey $hwnd 122
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-pins-windows.png'
        Send-WorkbenchKey $hwnd 122
        Start-Sleep -Milliseconds 600
        Send-WorkbenchKey $hwnd 121
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-html-windows.png'
        Send-WorkbenchKey $hwnd 27
        Start-Sleep -Milliseconds 600
        Send-WorkbenchKey $hwnd 120
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-preview-windows.png'
        foreach ($key in @(9,9,9,13)) {
            Send-WorkbenchKey $hwnd $key
            Start-Sleep -Milliseconds 350
        }
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-linked-windows.png'
        $ctrlScan = [PreviewWindow]::MapVirtualKeyW(17,0) -shl 16
        [void][PreviewWindow]::PostMessageW($hwnd,256,17,($ctrlScan -bor 1))
        Send-WorkbenchKey $hwnd 189
        Send-WorkbenchKey $hwnd 189
        [void][PreviewWindow]::PostMessageW($hwnd,257,17,($ctrlScan -bor -1073741823))
        Start-Sleep -Seconds 2
        Save-WorkbenchImage $hwnd 'designer-zoom-windows.png'
        [void]$child.CloseMainWindow()
        if (!$child.WaitForExit(5000) -or $child.ExitCode -ne 0) { throw "Unexpected close" }
        return
    }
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
