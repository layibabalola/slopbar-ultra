# Windows only. This script has no network access and never writes the password to the console.
[CmdletBinding()]
param([switch]$Create)
$ErrorActionPreference='Stop'
$folder=Join-Path $env:LOCALAPPDATA 'SlopBarUltraOwner'
$path=Join-Path $folder 'dashboard.dpapi'
if ($Create -and !(Test-Path -LiteralPath $folder)) {
    New-Item -ItemType Directory -Path $folder | Out-Null
}
if ((Get-Item -LiteralPath $folder -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) {
    throw 'Unexpected link in the private folder.'
}
Add-Type -AssemblyName System.Security
$scope=[Security.Cryptography.DataProtectionScope]::CurrentUser
if ($Create) {
    if (Test-Path -LiteralPath $path) {throw 'A password already exists. No changes made.'}
    $bytes=New-Object byte[] 32
    $rng=[Security.Cryptography.RandomNumberGenerator]::Create()
    try {
        $rng.GetBytes($bytes)
        $protected=[Security.Cryptography.ProtectedData]::Protect($bytes,$null,$scope)
        $file=[IO.File]::Open($path,'CreateNew','Write','None')
        try { $file.Write($protected,0,$protected.Length); $file.Flush($true) }
        finally { $file.Dispose() }
    } finally {
        $rng.Dispose()
        [Array]::Clear($bytes,0,$bytes.Length)
    }
    return
}
$item=Get-Item -LiteralPath $path -Force
if ($item.Length -gt 4096 -or ($item.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
    throw 'Unexpected password file.'
}
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing
[Windows.Forms.Application]::EnableVisualStyles()
$form=New-Object Windows.Forms.Form
$form.Text='SlopBar Ultra dashboard'
$form.StartPosition='CenterScreen'
$form.FormBorderStyle='FixedDialog'
$form.MaximizeBox=$false
$form.ClientSize=New-Object Drawing.Size(540,146)
$form.Font=New-Object Drawing.Font('Segoe UI',10)
$label=New-Object Windows.Forms.Label
$label.SetBounds(16,14,510,26)
$label.Text='Username   owner'
$box=New-Object Windows.Forms.TextBox
$box.Font=New-Object Drawing.Font('Consolas',12)
$box.SetBounds(16,49,506,32)
$box.ReadOnly=$true
$box.UseSystemPasswordChar=$true
$show=New-Object Windows.Forms.CheckBox
$show.SetBounds(16,92,240,32)
$show.Text='Show dashboard password'
$show.Add_CheckedChanged({ $box.UseSystemPasswordChar = !$show.Checked })
$close=New-Object Windows.Forms.Button
$close.SetBounds(412,92,110,34)
$close.Text='Close'
$close.Add_Click({$form.Close()})
$form.CancelButton=$close
$form.Controls.AddRange(@($label,$box,$show,$close))
$form.Add_Deactivate({$show.Checked=$false})
$timer=New-Object Windows.Forms.Timer
$timer.Interval=60000
$timer.Add_Tick({$form.Close()})
$bytes=[Security.Cryptography.ProtectedData]::Unprotect([IO.File]::ReadAllBytes($path),$null,$scope)
try {
    if ($bytes.Length -ne 32) {throw 'Unexpected password format.'}
    $box.Text=[Convert]::ToBase64String($bytes).TrimEnd('=').Replace('+','-').Replace('/','_')
    $timer.Start()
    $null=$form.ShowDialog()
} finally {
    [Array]::Clear($bytes,0,$bytes.Length)
    $timer.Dispose()
    $form.Dispose()
}
