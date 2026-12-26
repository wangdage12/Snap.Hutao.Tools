$installer = New-Object -ComObject WindowsInstaller.Installer
$db = $installer.OpenDatabase($env:HUTAO_MSI_PATH, 0)
$view = $db.OpenView('SELECT Property, Value FROM Property')
$view.Execute()
$values = @{}
while ($record = $view.Fetch()) {
    $values[$record.StringData(1)] = $record.StringData(2)
}
$view.Close()
if ($values.UpgradeCode -ne '{121203BE-60CB-408F-92CC-7080F6598E68}' -or $values.ProductName -ne 'Snap.Hutao' -or $values.WIXUI_INSTALLDIR -ne 'INSTALLFOLDER') {
    throw 'Not a compatible Snap.Hutao MSI package.'
}
[pscustomobject]@{
    productCode=$values.ProductCode
    version=$values.ProductVersion
    installed=($installer.ProductState($values.ProductCode) -eq 5)
} | ConvertTo-Json -Compress
