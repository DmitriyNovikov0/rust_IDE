<#
.SYNOPSIS
    Готовый к раздаче архив Rust-IDE PHP для Windows (для GitHub Releases).

.DESCRIPTION
    Собирает release через build.ps1 (если не передан -SkipBuild) и
    складывает в dist\Rust-IDE-PHP-<версия>-windows-x64\ всё, что нужно
    для запуска без Rust и без исходников:

        rust-ide.exe          программа (C-рантайм вшит, VC++ Redistributable не нужен)
        conpty.dll,
        OpenConsole.exe       терминал (ConPTY от Microsoft, лицензия MIT)
        plugins\*.dll         подсветка и проверка PHP и Blade
        modules\*.dll         модули: базы данных, Xdebug, логи Laravel
        languages\<id>\       подсветка других языков (tree-sitter)
        servers\              языковой сервер PHPantom (лицензия MIT), если собран
        LICENSE, README.md, ПРОЧТИ.txt

    Рядом кладёт .zip этой папки и печатает его SHA-256.
    PHP и Composer в архив не входят: PHP кладут в папку tools рядом
    с rust-ide.exe, Composer IDE скачивает сама (меню PHP в терминале).

.EXAMPLE
    .\package.ps1              # Собрать и упаковать
    .\package.ps1 -SkipBuild   # Упаковать то, что уже собрано
#>

[CmdletBinding()]
param(
    [switch]$SkipBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$ProjectRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$ReleaseDir  = Join-Path $ProjectRoot 'target\release'

function Write-Step([string]$text) {
    Write-Host ""
    Write-Host "==> $text" -ForegroundColor Cyan
}

# Версия из [package] в Cargo.toml.
$cargo = Get-Content -LiteralPath (Join-Path $ProjectRoot 'Cargo.toml') -Encoding UTF8
$version = $null
$inPackage = $false
foreach ($line in $cargo) {
    if ($line -match '^\s*\[(.+)\]\s*$') { $inPackage = ($Matches[1] -eq 'package'); continue }
    if ($inPackage -and $line -match '^\s*version\s*=\s*"([^"]+)"') { $version = $Matches[1]; break }
}
if (-not $version) { throw 'Не нашёл version в [package] файла Cargo.toml.' }

if (-not $SkipBuild) {
    Write-Step "Сборка release (build.ps1)..."
    & (Join-Path $ProjectRoot 'build.ps1') -ForceAll
    if (-not $?) { throw 'build.ps1 завершился с ошибкой.' }
}

Write-Step "Проверка собранного..."
$exe = Join-Path $ReleaseDir 'rust-ide.exe'
$required = @(
    $exe,
    (Join-Path $ReleaseDir 'conpty.dll'),
    (Join-Path $ReleaseDir 'OpenConsole.exe')
)
foreach ($file in $required) {
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) {
        throw "Нет файла $file. Запустите сборку (deploy.bat) или package.ps1 без -SkipBuild."
    }
}
$pluginsDir   = Join-Path $ProjectRoot 'plugins'
$modulesDir   = Join-Path $ProjectRoot 'modules'
$languagesDir = Join-Path $ProjectRoot 'languages'
$serversDir   = Join-Path $ProjectRoot 'servers'
$plugins = @(Get-ChildItem -LiteralPath $pluginsDir -Filter '*.dll' -File -ErrorAction SilentlyContinue)
if ($plugins.Count -eq 0) { throw "В $pluginsDir нет плагинов (*.dll)." }
$modules = @(Get-ChildItem -LiteralPath $modulesDir -Filter '*.dll' -File -ErrorAction SilentlyContinue)
if ($modules.Count -eq 0) { throw "В $modulesDir нет модулей (*.dll)." }
$packs = @(Get-ChildItem -LiteralPath $languagesDir -Directory -ErrorAction SilentlyContinue |
    Where-Object { Test-Path -LiteralPath (Join-Path $_.FullName 'package.json') })
if ($packs.Count -eq 0) { throw "В $languagesDir нет языковых пакетов." }
$server = Join-Path $serversDir 'phpantom_lsp.exe'
$hasServer = Test-Path -LiteralPath $server -PathType Leaf
if (-not $hasServer) {
    Write-Host "  Нет $server — архив будет без автодополнения PHP (соберите без -SkipServer)." -ForegroundColor Yellow
}

$name = "Rust-IDE-PHP-$version-windows-x64"
$distRoot = Join-Path $ProjectRoot 'dist'
$out = Join-Path $distRoot $name
$zip = Join-Path $distRoot "$name.zip"

Write-Step "Сборка папки $name..."
if (Test-Path -LiteralPath $out) { Remove-Item -LiteralPath $out -Recurse -Force }
if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
New-Item -ItemType Directory -Path $out | Out-Null

foreach ($file in $required) { Copy-Item -LiteralPath $file -Destination $out }

foreach ($set in @(@{ Dir = 'plugins'; Files = $plugins }, @{ Dir = 'modules'; Files = $modules })) {
    $target = Join-Path $out $set.Dir
    New-Item -ItemType Directory -Path $target | Out-Null
    foreach ($dll in $set.Files) { Copy-Item -LiteralPath $dll.FullName -Destination $target }
}

$outLanguages = Join-Path $out 'languages'
New-Item -ItemType Directory -Path $outLanguages | Out-Null
foreach ($pack in $packs) {
    $target = Join-Path $outLanguages $pack.Name
    New-Item -ItemType Directory -Path $target | Out-Null
    # Только то, что читает IDE: грамматика и запросы подсветки.
    Get-ChildItem -LiteralPath $pack.FullName -File |
        Where-Object { $_.Extension -in @('.dll', '.json', '.scm') } |
        ForEach-Object { Copy-Item -LiteralPath $_.FullName -Destination $target }
}

if ($hasServer) {
    $outServers = Join-Path $out 'servers'
    New-Item -ItemType Directory -Path $outServers | Out-Null
    Copy-Item -LiteralPath $server -Destination $outServers
    $marker = Join-Path $serversDir 'phpantom_lsp.version'
    if (Test-Path -LiteralPath $marker) { Copy-Item -LiteralPath $marker -Destination $outServers }
}


foreach ($doc in @('LICENSE', 'README.md')) {
    $path = Join-Path $ProjectRoot $doc
    if (Test-Path -LiteralPath $path) { Copy-Item -LiteralPath $path -Destination $out }
}

$readme = @"
Rust-IDE PHP $version — нативная IDE в духе PhpStorm для PHP, Blade и Laravel.

ЗАПУСК
  Распакуйте архив в любую папку (например C:\Programs\Rust-IDE-PHP)
  и запустите rust-ide.exe. Установка не нужна. Папки plugins, modules,
  languages и servers должны лежать рядом с rust-ide.exe.

PHP И COMPOSER
  * Скачайте PHP для Windows (windows.php.net, архив «VS16/VS17 x64
    Non Thread Safe»), распакуйте в папку tools рядом с rust-ide.exe,
    например tools\PHP-8.3. Можно положить несколько версий.
  * Версия выбирается в меню «PHP» над терминалом и запоминается для
    каждого проекта; без выбора IDE смотрит на "php" в composer.json.
  * Там же кнопка «Скачать Composer» и создание php.ini.
  * Уже установленный в системе PHP (в PATH) тоже работает.

ЧТО ЕЩЁ
  * Git (git-scm.com) — для панели Git и журнала.
  * Автодополнение и ошибки PHP — языковой сервер PHPantom из папки
    servers (лицензия MIT, github.com/PHPantom-dev/phpantom_lsp).
  * Отладка — расширение Xdebug в PHP (xdebug.org), порт 9003.

НАСТРОЙКИ
  Хранятся в %APPDATA%\rust-ide.

Исходники, описание и сообщения об ошибках: README.md и страница проекта
на GitHub. Лицензия MIT (файл LICENSE).
"@
# С BOM, чтобы Блокнот на любой Windows показал кириллицу.
$utf8Bom = New-Object System.Text.UTF8Encoding($true)
[System.IO.File]::WriteAllText((Join-Path $out 'ПРОЧТИ.txt'), ($readme -replace "`r?`n", "`r`n"), $utf8Bom)

Write-Step "Архив $name.zip..."
Compress-Archive -Path $out -DestinationPath $zip -CompressionLevel Optimal
$hash = (Get-FileHash -LiteralPath $zip -Algorithm SHA256).Hash.ToLower()
$size = [math]::Round((Get-Item -LiteralPath $zip).Length / 1MB, 1)

Write-Host ""
Write-Host "Готово: $zip ($size МБ)" -ForegroundColor Green
Write-Host "SHA-256: $hash"
Write-Host ""
Write-Host "Выложить: GitHub -> Releases -> Draft a new release -> тег v$version -> прикрепить zip."
