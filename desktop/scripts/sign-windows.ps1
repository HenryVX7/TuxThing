#Requires -Version 5.1
<#
.SYNOPSIS
Signs TuxThing's Windows binaries with the owner's self-signed code-signing certificate.

.DESCRIPTION
With -Init, creates the certificate in Cert:\CurrentUser\My unless a valid one with the TuxThing subject
is already there, and exports only its public part as a .cer file.

With a path, signs that file with signtool, SHA-256 and an RFC 3161 timestamp, then checks the signer.
Tauri runs this for every binary it bundles through bundle.windows.signCommand.
If no timestamp server answers, signing fails unless TUXTHING_SIGN_NO_TIMESTAMP is 1.

.EXAMPLE
powershell -ExecutionPolicy Bypass -File desktop\scripts\sign-windows.ps1 -Init

.EXAMPLE
powershell -ExecutionPolicy Bypass -File desktop\scripts\sign-windows.ps1 .\TuxThing_1.0.0_x64-setup.exe
#>
[CmdletBinding(DefaultParameterSetName = 'Sign')]
param(
    [Parameter(ParameterSetName = 'Sign', Mandatory = $true, Position = 0)]
    [string] $Path,

    [Parameter(ParameterSetName = 'Init', Mandatory = $true)]
    [switch] $Init,

    [Parameter(ParameterSetName = 'Init')]
    [string] $CerPath = (Join-Path (Get-Location) 'TuxThing-code-signing.cer')
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$Subject = 'CN=TuxThing Release Signing'
$TimestampServers = @(
    'http://timestamp.digicert.com',
    'http://timestamp.sectigo.com',
    'http://timestamp.globalsign.com/tsa/r6advanced1'
)

function Get-SigningCertificate {
    # Not -CodeSigningCert: in Windows PowerShell 5.1 it skips certificates whose key is in a CNG
    # provider, which New-SelfSignedCertificate uses. Check the Code Signing EKU directly instead.
    Get-ChildItem -Path Cert:\CurrentUser\My |
        Where-Object {
            $_.Subject -eq $Subject -and $_.HasPrivateKey -and $_.NotAfter -gt (Get-Date) -and
            (@($_.EnhancedKeyUsageList | ForEach-Object { $_.ObjectId }) -contains '1.3.6.1.5.5.7.3.3')
        } |
        Sort-Object -Property NotBefore -Descending |
        Select-Object -First 1
}

function Find-SignTool {
    if ($env:TAURI_WINDOWS_SIGNTOOL_PATH) {
        return $env:TAURI_WINDOWS_SIGNTOOL_PATH
    }
    $onPath = Get-Command -Name signtool.exe -ErrorAction SilentlyContinue
    if ($onPath) {
        return $onPath.Source
    }
    $arch = if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64') { 'arm64' } else { 'x64' }
    $kits = Join-Path -Path ${env:ProgramFiles(x86)} -ChildPath 'Windows Kits\10\bin'
    $found = Get-ChildItem -Path $kits -Filter signtool.exe -Recurse -ErrorAction SilentlyContinue |
        Where-Object { $_.Directory.Name -eq $arch } |
        Sort-Object -Property FullName -Descending |
        Select-Object -First 1
    if (-not $found) {
        throw ("signtool.exe not found. It comes with the Windows SDK: in the Visual Studio Installer add " +
            "'Windows 11 SDK' under Individual components (or run winget install Microsoft.WindowsSDK.10.0.26100), " +
            "or set TAURI_WINDOWS_SIGNTOOL_PATH to signtool.exe.")
    }
    $found.FullName
}

function Initialize-SigningCertificate {
    $cert = Get-SigningCertificate
    if ($cert) {
        Write-Host "Using the existing certificate $($cert.Thumbprint), valid until $($cert.NotAfter.ToString('yyyy-MM-dd'))."
    } else {
        $cert = New-SelfSignedCertificate -Subject $Subject -FriendlyName 'TuxThing release signing' `
            -Type CodeSigningCert -KeyAlgorithm RSA -KeyLength 3072 -HashAlgorithm SHA256 `
            -KeyUsage DigitalSignature -KeyExportPolicy Exportable `
            -NotAfter (Get-Date).AddYears(15) -CertStoreLocation Cert:\CurrentUser\My
        Write-Host "Created certificate $($cert.Thumbprint), valid until $($cert.NotAfter.ToString('yyyy-MM-dd'))."
        Write-Host 'Back up its private key now (packaging/rust/README.md, Windows signing).'
    }
    Export-Certificate -Cert $cert -FilePath $CerPath -Type CERT | Out-Null
    Write-Host "Public certificate: $CerPath"
    Write-Host "Thumbprint (SHA-1): $($cert.Thumbprint)"
    Write-Host "SHA-256 of the .cer: $((Get-FileHash -LiteralPath $CerPath -Algorithm SHA256).Hash)"
}

function Invoke-Signing([string] $File) {
    $cert = Get-SigningCertificate
    if (-not $cert) {
        throw ("No valid '$Subject' certificate with a private key in Cert:\CurrentUser\My. Restore the backup " +
            "(packaging/rust/README.md, Windows signing); run this script with -Init only for the first release " +
            "or a planned rotation. To build unsigned, run: npm run package -- --no-sign")
    }
    $signtool = Find-SignTool
    $sign = @('sign', '/fd', 'sha256', '/sha1', $cert.Thumbprint, '/d', 'TuxThing')

    $signed = $false
    foreach ($server in $TimestampServers) {
        & $signtool @sign /tr $server /td sha256 $File
        if ($LASTEXITCODE -eq 0) {
            $signed = $true
            break
        }
        Write-Warning "Signing with the timestamp server $server failed."
    }
    if (-not $signed) {
        if ($env:TUXTHING_SIGN_NO_TIMESTAMP -ne '1') {
            throw ("Could not sign $File with a timestamp. If no timestamp server is reachable, set " +
                "TUXTHING_SIGN_NO_TIMESTAMP=1 to sign without one; that signature stops verifying when the certificate expires.")
        }
        Write-Warning "Signing $File without a timestamp."
        & $signtool @sign $File
        if ($LASTEXITCODE -ne 0) {
            throw "signtool could not sign $File."
        }
    }

    $signature = Get-AuthenticodeSignature -LiteralPath $File
    if (-not $signature.SignerCertificate -or $signature.SignerCertificate.Thumbprint -ne $cert.Thumbprint) {
        throw "$File is not signed by $($cert.Thumbprint) after signing."
    }
}

if ($Init) {
    Initialize-SigningCertificate
} else {
    Invoke-Signing (Resolve-Path -LiteralPath $Path).ProviderPath
}
