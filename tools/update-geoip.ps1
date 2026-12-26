# Replaces the built-in peer country database with this month's DB-IP Lite
# (CC BY 4.0, https://db-ip.com). Run from anywhere, then build and commit.
param([string]$Month = (Get-Date).ToUniversalTime().ToString("yyyy-MM"))
$ErrorActionPreference = "Stop"

$target = Join-Path (Split-Path -Parent $PSScriptRoot) "app\assets\dbip-country-lite.mmdb.gz"
$url = "https://download.db-ip.com/free/dbip-country-lite-$Month.mmdb.gz"
$download = "$target.new"
Invoke-WebRequest -Uri $url -OutFile $download -UseBasicParsing
Move-Item -Force $download $target
Write-Output "Saved $url to $target"
