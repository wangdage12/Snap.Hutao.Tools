$installer = New-Object -ComObject WindowsInstaller.Installer
$items = foreach ($product in $installer.RelatedProducts('{121203BE-60CB-408F-92CC-7080F6598E68}')) {
    if ($installer.ProductState($product) -ne 5) { continue }
    $version = $installer.ProductInfo($product, 'VersionString')
    $path = $installer.ProductInfo($product, 'InstallLocation')
    # Older packages did not write ARPINSTALLLOCATION.
    $exe = $installer.ComponentPath($product, '{F6B3AF21-2A92-5E62-A3AE-622709448359}')
    if ($exe -and [IO.Path]::IsPathRooted($exe)) {
        $path = [IO.Path]::GetDirectoryName($exe)
    }
    if (!$path) {
        $legacy = Get-ItemPropertyValue -LiteralPath 'HKCU:\Software\Snap.Hutao.Installer' -Name MSIInstallPath -ErrorAction SilentlyContinue
        if ($legacy -and [IO.File]::Exists([IO.Path]::Combine($legacy, 'Snap.Hutao.exe'))) { $path = $legacy }
    }
    if ($path) { $path = $path.TrimEnd('\', '/') }
    [pscustomobject]@{packageType='msi'; productCode=$product; version=[string]$version; installPath=[string]$path}
}
$items | Sort-Object { [version]$_.version } -Descending | Select-Object -First 1 | ConvertTo-Json -Compress
