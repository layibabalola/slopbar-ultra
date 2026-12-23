param([switch]$Apply)
$ErrorActionPreference='Stop'
if($env:OS -ne 'Windows_NT'){throw 'Run in the Windows profile that runs SlopBar.'}
$local=[Environment]::GetFolderPath('LocalApplicationData')
$dir=Join-Path $local 'dev.thelio.slopbar'
$marker=Join-Path $dir 'usage-excluded'
if(!(Test-Path -LiteralPath $dir -PathType Container)){throw 'No SlopBar profile found.'}
foreach($path in $local,$dir){if((Get-Item -Force -LiteralPath $path).Attributes -band [IO.FileAttributes]::ReparsePoint){throw 'Unexpected link.'}}
if(![IO.File]::Exists($marker)){
 if(!$Apply){"Would create $marker (0 bytes). Run with -Apply to exclude this profile."; return}
 $handle=[IO.File]::Open($marker,'CreateNew','Write','None')
 $handle.Dispose()
}
$entry=Get-Item -LiteralPath $marker -Force
if($entry.Length -ne 0 -or ($entry.Attributes -band [IO.FileAttributes]::ReparsePoint)){throw 'Unexpected marker. Left unchanged.'}
"host=$env:COMPUTERNAME usage-excluded=True bytes=0"
