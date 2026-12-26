$cert = [System.Security.Cryptography.X509Certificates.X509Certificate2]::new($env:HUTAO_CERT)
$signature = Get-AuthenticodeSignature -LiteralPath $env:HUTAO_MSIX
$keyHash = [Convert]::ToBase64String([Security.Cryptography.SHA256]::Create().ComputeHash($cert.GetPublicKey()))
if ($keyHash -cne 'eYLLe52seCoYi6F7bRuOu6+BPUvhJTepK3CgKHjJh/c=' -or
    $cert.Subject -ne 'CN=wdg12' -or $signature.SignerCertificate.Thumbprint -ne $cert.Thumbprint -or
    $signature.Status -notin 'Valid','UnknownError','NotTrusted' -or $cert.NotAfter -lt (Get-Date)) {
    throw 'MSIX signature or publisher certificate mismatch.'
}
# Trust only this leaf certificate. Add-AppxPackage verifies the package signature.
if (!(Test-Path -LiteralPath "Cert:\LocalMachine\TrustedPeople\$($cert.Thumbprint)")) {
    Import-Certificate -FilePath $env:HUTAO_CERT -CertStoreLocation 'Cert:\LocalMachine\TrustedPeople' | Out-Null
}
Add-AppxPackage -Path $env:HUTAO_MSIX -ForceApplicationShutdown
