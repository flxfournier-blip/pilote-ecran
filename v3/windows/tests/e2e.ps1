<#
.SYNOPSIS
    Essai de bout en bout de ecran.exe sous Windows : service, banc WinForms, gestes vérifiés, garde-fous.

.DESCRIPTION
    Démarre `ecran service` (caché) sur un port et un dossier d'état à part (jamais ceux du poste), attend /sante,
    puis enchaîne les vérifications. Chaque étape écrit UNE ligne dans le fichier de résultats et l'essai continue :

        OK|ECHEC|AVERT  étape  code=N  sortie (tronquée)

    AVERT = ce qui ne dépend pas de ecran (OCR sans langue installée, libellé d'état inconnu) ou ne se juge pas sûrement.
    À côté des résultats : capture.png (dernière capture `ecran voir`), journal.txt (`ecran journal 1000`), service.log.
    Code de sortie = nombre d'ECHEC. Aucun secret n'est écrit (la valeur d'essai est masquée partout).

.PARAMETER Exe
    Chemin de ecran.exe.
.PARAMETER Sortie
    Fichier de résultats (créé ou remplacé).
.PARAMETER Port
    Port du service d'essai (défaut 8893 ; jamais 8793, celui du poste).

.EXAMPLE
    powershell -NoProfile -ExecutionPolicy Bypass -File e2e.ps1 -Exe ..\target\release\ecran.exe -Sortie resultats\e2e.txt
#>
param(
    [Parameter(Mandatory = $true)][string]$Exe,
    [Parameter(Mandatory = $true)][string]$Sortie,
    [int]$Port = 8893
)

$ErrorActionPreference = 'Continue'
$utf8 = New-Object System.Text.UTF8Encoding $false
$Coche = [string][char]0x2713          # ✓
$SecretEssai = 'MotDePasse-Essai-42'   # valeur d'essai : ne doit JAMAIS ressortir
$TexteTape = 'zqxj42'

$Exe = (Resolve-Path -LiteralPath $Exe).Path
$Sortie = $ExecutionContext.SessionState.Path.GetUnresolvedProviderPathFromPSPath($Sortie)
$dossierSortie = Split-Path -Parent $Sortie
New-Item -ItemType Directory -Force -Path $dossierSortie | Out-Null
[System.IO.File]::WriteAllText($Sortie, '', $utf8)
$banc = Join-Path $PSScriptRoot 'banc.ps1'

# Un dossier d'état et un port à part : l'essai ne touche ni au service ni à la réservation du poste.
$etatEssai = Join-Path ([System.IO.Path]::GetTempPath()) ('ecran-e2e-' + [guid]::NewGuid().ToString('N').Substring(0, 8))
New-Item -ItemType Directory -Force -Path $etatEssai | Out-Null
$env:PILOTE_ETAT = $etatEssai
$env:PILOTE_REGARD_PORT = "$Port"
$env:PILOTE_AGENT = 'e2e'
Remove-Item Env:ECRAN_JETON -ErrorAction SilentlyContinue

$compte = @{ OK = 0; ECHEC = 0; AVERT = 0 }

function Ecrire([string]$Ligne) {
    [System.IO.File]::AppendAllText($Sortie, $Ligne + "`r`n", $utf8)
    Write-Host $Ligne
}

# Une ligne de résultat. La sortie est ramenée à une ligne, tronquée, et la valeur secrète d'essai y est masquée.
function Noter([string]$Statut, [string]$Etape, $Code, [string]$Texte) {
    if ($null -eq $Texte) { $Texte = '' }
    $t = $Texte.Replace($SecretEssai, '<secret>') -replace "`r", '' -replace "`n", ' | '
    $t = $t.Trim()
    if ($t.Length -gt 300) { $t = $t.Substring(0, 300) + '...' }
    Ecrire ('{0,-5}  {1}  code={2}  {3}' -f $Statut, $Etape, $Code, $t)
    $compte[$Statut]++
}

# Un argument cité selon les règles de la ligne de commande Windows (CommandLineToArgvW).
function Citer([string]$a) {
    if ($a.Length -eq 0) { return '""' }
    if ($a -notmatch '[\s"]') { return $a }
    $r = New-Object System.Text.StringBuilder
    [void]$r.Append('"')
    $barres = 0
    foreach ($c in $a.ToCharArray()) {
        if ($c -eq [char]92) { $barres++; continue }                       # \
        if ($c -eq [char]34) {                                             # "
            [void]$r.Append([string]::new([char]92, 2 * $barres + 1)); [void]$r.Append('"'); $barres = 0; continue
        }
        if ($barres -gt 0) { [void]$r.Append([string]::new([char]92, $barres)); $barres = 0 }
        [void]$r.Append($c)
    }
    [void]$r.Append([string]::new([char]92, 2 * $barres)); [void]$r.Append('"')
    return $r.ToString()
}

# Lance ecran.exe : sortie et erreur lues en UTF-8, entrée standard fournie (ou fermée), délai borné.
function Ecran([string[]]$Arguments, [string]$Entree = '', [int]$DelaiS = 150) {
    $psi = New-Object System.Diagnostics.ProcessStartInfo
    $psi.FileName = $Exe
    $psi.Arguments = (($Arguments | ForEach-Object { Citer $_ }) -join ' ')
    $psi.UseShellExecute = $false
    $psi.CreateNoWindow = $true
    $psi.RedirectStandardInput = $true
    $psi.RedirectStandardOutput = $true
    $psi.RedirectStandardError = $true
    $psi.StandardOutputEncoding = $utf8
    $psi.StandardErrorEncoding = $utf8
    $p = [System.Diagnostics.Process]::Start($psi)
    $lectureSortie = $p.StandardOutput.ReadToEndAsync()
    $lectureErreur = $p.StandardError.ReadToEndAsync()
    if ($Entree.Length -gt 0) {
        $octets = $utf8.GetBytes($Entree)
        try { $p.StandardInput.BaseStream.Write($octets, 0, $octets.Length); $p.StandardInput.BaseStream.Flush() } catch {}
    }
    try { $p.StandardInput.Close() } catch {}
    if (-not $p.WaitForExit($DelaiS * 1000)) {
        try { $p.Kill() } catch {}
        $m = "ecran $($Arguments -join ' ') : délai de $DelaiS s dépassé"
        return [pscustomobject]@{ Code = -1; Sortie = ''; Erreur = $m; Tout = $m }
    }
    $p.WaitForExit()
    $o = $lectureSortie.Result
    $e = $lectureErreur.Result
    return [pscustomobject]@{ Code = $p.ExitCode; Sortie = $o; Erreur = $e; Tout = ($o + $e) }
}

# La première référence eN d'une ligne de la page qui correspond au motif (expression régulière).
function Reference([string]$Page, [string]$Motif) {
    foreach ($ligne in ($Page -split "`r?`n")) {
        if (($ligne -match $Motif) -and ($ligne -match '\b(e\d+)\b')) { return $Matches[1] }
    }
    return $null
}

function Sante {
    try { return Invoke-RestMethod -Uri "http://127.0.0.1:$Port/sante" -TimeoutSec 2 -ErrorAction Stop } catch { return $null }
}

# Le cadre d'après `ecran etat` : 'actif', 'absent' ou 'inconnu' (le libellé exact appartient au service).
function Cadre([string]$Etat) {
    foreach ($ligne in ($Etat -split "`r?`n")) {
        if ($ligne -notmatch '(?i)cadre') { continue }
        if ($ligne -match '(?i)absent|retir|inactif|non affich|aucun|masqu|cach') { return 'absent' }
        if ($ligne -match '(?i)actif|affich|orange|rouge|visible') { return 'actif' }
    }
    return 'inconnu'
}

function Processus-Banc {
    @(Get-CimInstance Win32_Process -ErrorAction SilentlyContinue |
        Where-Object { $_.CommandLine -and $_.CommandLine -like '*banc.ps1*' -and $_.ProcessId -ne $PID })
}

# ---------------------------------------------------------------------------------------------------------------
Ecrire ('# e2e ecran (Windows) — {0:yyyy-MM-dd HH:mm:ss} — {1}' -f (Get-Date), $Exe)
$v = Ecran @('--version')
Ecrire ('# version : {0} — {1} — PowerShell {2} — port {3}' -f $v.Sortie.Trim(), [System.Environment]::OSVersion.VersionString, $PSVersionTable.PSVersion, $Port)

# 1. Le service, caché, dans cette session.
$journalService = Join-Path $dossierSortie 'service.log'
$sortieService = Join-Path $dossierSortie 'service-stdout.log'
$service = $null
try {
    $service = Start-Process -FilePath $Exe -ArgumentList @('service', '--port', "$Port") -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput $sortieService -RedirectStandardError $journalService
} catch {
    Noter 'ECHEC' 'service' '-' "démarrage impossible : $($_.Exception.Message)"
}
$sante = $null
$fin = (Get-Date).AddSeconds(20)
while ($service -and (Get-Date) -lt $fin) {
    $sante = Sante
    if ($sante -or $service.HasExited) { break }
    Start-Sleep -Milliseconds 300
}
if (-not $sante) {
    $log = ''
    if (Test-Path $journalService) { $log = Get-Content -Raw -LiteralPath $journalService -ErrorAction SilentlyContinue }
    $codeService = '-'
    if ($service -and $service.HasExited) { $codeService = $service.ExitCode }
    Noter 'ECHEC' 'service /sante' $codeService "le service ne répond pas en 20 s : $log"
    Ecrire ('# bilan : OK={0} AVERT={1} ECHEC={2} (étapes suivantes non jouées : pas de service)' -f $compte.OK, $compte.AVERT, $compte.ECHEC)
    if ($service -and -not $service.HasExited) { Stop-Process -Id $service.Id -Force -ErrorAction SilentlyContinue }
    exit $compte.ECHEC
}
Noter 'OK' 'service /sante' 0 ("pid {0}, version {1}, pret={2}" -f $sante.pid, $sante.version, $sante.pret)

# 2. etat
$r = Ecran @('etat')
if ($r.Code -eq 0) { Noter 'OK' 'etat' $r.Code $r.Tout } else { Noter 'ECHEC' 'etat' $r.Code $r.Tout }

# 3. prendre : code 0, le cadre affiché d'après `etat`.
$r = Ecran @('prendre')
$e = Ecran @('etat')
$cadre = Cadre $e.Sortie
if ($r.Code -ne 0) { Noter 'ECHEC' 'prendre' $r.Code $r.Tout }
elseif ($cadre -eq 'actif') { Noter 'OK' 'prendre (cadre actif dans etat)' $r.Code ($r.Tout + ' || ' + $e.Tout) }
elseif ($cadre -eq 'absent') { Noter 'ECHEC' 'prendre (cadre absent dans etat)' $r.Code $e.Tout }
else { Noter 'AVERT' 'prendre (cadre illisible dans etat)' $r.Code $e.Tout }

# 4. lancer le banc (fenêtre de l'agent).
$r = Ecran @('lancer', 'powershell', '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $banc) -DelaiS 60
if ($r.Code -eq 0) { Noter 'OK' 'lancer banc.ps1' $r.Code $r.Tout } else { Noter 'ECHEC' 'lancer banc.ps1' $r.Code $r.Tout }

# 5. fenetres contient « Banc ecran » (la fenêtre WinForms peut naître après la console).
$fin = (Get-Date).AddSeconds(20)
do {
    $r = Ecran @('fenetres')
    if ($r.Sortie -match 'Banc ecran') { break }
    Start-Sleep -Milliseconds 500
} while ((Get-Date) -lt $fin)
if ($r.Code -eq 0 -and $r.Sortie -match 'Banc ecran') { Noter 'OK' 'fenetres contient Banc ecran' $r.Code $r.Tout }
else { Noter 'ECHEC' 'fenetres contient Banc ecran' $r.Code $r.Tout }

# 6. fenetre « Banc ecran » au premier plan (fenêtre de l'agent : sans --dans).
$r = Ecran @('fenetre', 'Banc ecran')
if ($r.Code -eq 0) { Noter 'OK' 'fenetre Banc ecran' $r.Code $r.Tout } else { Noter 'ECHEC' 'fenetre Banc ecran' $r.Code $r.Tout }

# 7. regard : « Valider » et des eN.
$r = Ecran @('regard')
if ($r.Code -eq 0 -and $r.Sortie -match 'Valider' -and $r.Sortie -match '\be\d+\b') {
    Noter 'OK' 'regard (Valider, eN)' $r.Code $r.Tout
} else {
    $f = Ecran @('regard', '--fenetre', 'Banc ecran')
    if ($f.Code -eq 0 -and $f.Sortie -match 'Valider' -and $f.Sortie -match '\be\d+\b') {
        Noter 'AVERT' 'regard (Valider vu seulement avec --fenetre : la fenêtre active n''est pas le banc)' $r.Code $r.Tout
    } else {
        Noter 'ECHEC' 'regard (Valider, eN)' $r.Code ($r.Tout + ' || ' + $f.Tout)
    }
}

# 7 bis. Relevé complet du banc pour le diagnostic (ce qu'UI Automation expose : rôles, valeurs, motifs).
$d = Ecran @('regard', '--fenetre', 'Banc ecran', '--tout', '--sans-memoire')
[System.IO.File]::WriteAllText((Join-Path $dossierSortie 'banc-regard.txt'), $d.Tout, $utf8)
$d = Ecran @('champs', '--fenetre', 'Banc ecran', '--json')
[System.IO.File]::WriteAllText((Join-Path $dossierSortie 'banc-carte.json'), $d.Tout, $utf8)

# 8. cliquer @"Valider", puis regard contient « clics=1 ».
$r = Ecran @('cliquer', '@Valider')
if ($r.Code -eq 0) { Noter 'OK' 'cliquer @Valider' $r.Code $r.Tout } else { Noter 'ECHEC' 'cliquer @Valider' $r.Code $r.Tout }
$fin = (Get-Date).AddSeconds(4)
do {
    $p = Ecran @('regard', '--fenetre', 'Banc ecran', '--sans-memoire')
    if ($p.Sortie -match 'clics=1') { break }
    Start-Sleep -Milliseconds 400
} while ((Get-Date) -lt $fin)
if ($p.Sortie -match 'clics=1') { Noter 'OK' 'regard contient clics=1' $p.Code ($p.Sortie -split "`r?`n" | Where-Object { $_ -match 'clics=' } | Select-Object -First 1) }
else { Noter 'ECHEC' 'regard contient clics=1' $p.Code $p.Tout }
$pageBanc = $p.Sortie

# 9. remplir @"Nom" (accents), relu conforme.
$r = Ecran @('remplir', '@Nom', 'FOURNIER éàç')
if ($r.Code -eq 0 -and $r.Sortie.TrimStart().StartsWith($Coche)) { Noter 'OK' 'remplir @Nom (relu)' $r.Code $r.Tout }
else { Noter 'ECHEC' 'remplir @Nom (relu)' $r.Code $r.Tout }

# 10. cocher @"Accepter" : coché, puis « déjà » (idempotent, aucun clic).
$r = Ecran @('cocher', '@Accepter')
if ($r.Code -eq 0 -and $r.Sortie.TrimStart().StartsWith($Coche)) { Noter 'OK' 'cocher @Accepter' $r.Code $r.Tout }
else { Noter 'ECHEC' 'cocher @Accepter' $r.Code $r.Tout }
$r = Ecran @('cocher', '@Accepter')
if ($r.Code -ne 0) { Noter 'ECHEC' 'cocher @Accepter encore (déjà fait)' $r.Code $r.Tout }
elseif ($r.Tout -match '(?i)d[ée]j[àa]|already') { Noter 'OK' 'cocher @Accepter encore (déjà fait)' $r.Code $r.Tout }
else { Noter 'AVERT' 'cocher @Accepter encore (code 0, sans « déjà »)' $r.Code $r.Tout }

# 11. choisir @"Pays" « Belgique ».
$r = Ecran @('choisir', '@Pays', 'Belgique')
if ($r.Code -eq 0 -and $r.Sortie.TrimStart().StartsWith($Coche)) { Noter 'OK' 'choisir @Pays Belgique' $r.Code $r.Tout }
else { Noter 'ECHEC' 'choisir @Pays Belgique' $r.Code $r.Tout }

# 12. regler @"Volume" 7.
$r = Ecran @('regler', '@Volume', '7')
if ($r.Code -eq 0) { Noter 'OK' 'regler @Volume 7' $r.Code $r.Tout } else { Noter 'ECHEC' 'regler @Volume 7' $r.Code $r.Tout }

# 13. remplir le secret par --stdin --secret : la valeur ne ressort jamais.
$r = Ecran @('remplir', '@Secret', '--stdin', '--secret') -Entree ($SecretEssai + "`r`n")
if ($r.Tout.Contains($SecretEssai)) { Noter 'ECHEC' 'remplir @Secret --stdin --secret (valeur AFFICHÉE)' $r.Code $r.Tout }
elseif ($r.Code -eq 0) { Noter 'OK' 'remplir @Secret --stdin --secret (valeur jamais affichée)' $r.Code $r.Tout }
else { Noter 'ECHEC' 'remplir @Secret --stdin --secret' $r.Code $r.Tout }

# 14. taper dans « Nom », puis touche ctrl+a.
$c = Ecran @('cliquer', '@Nom')
if ($c.Code -ne 0) { Noter 'ECHEC' 'cliquer @Nom (avant taper)' $c.Code $c.Tout }
$r = Ecran @('taper', $TexteTape)
if ($r.Code -eq 0) { Noter 'OK' 'taper' $r.Code $r.Tout } else { Noter 'ECHEC' 'taper' $r.Code $r.Tout }
$r = Ecran @('touche', 'ctrl+a')
if ($r.Code -eq 0) { Noter 'OK' 'touche ctrl+a' $r.Code $r.Tout } else { Noter 'ECHEC' 'touche ctrl+a' $r.Code $r.Tout }

# 15. lire l'eN du champ « Nom ».
$p = Ecran @('regard', '--fenetre', 'Banc ecran', '--sans-memoire')
$refNom = Reference $p.Sortie '«\s*Nom\s*»'
if (-not $refNom) { $refNom = Reference $p.Sortie 'Nom' }
if (-not $refNom) {
    Noter 'ECHEC' 'lire eN (aucun eN pour « Nom » dans regard)' $p.Code $p.Tout
} else {
    $r = Ecran @('lire', $refNom)
    if ($r.Code -eq 0 -and $r.Sortie -match 'FOURNIER') { Noter 'OK' "lire $refNom" $r.Code $r.Tout }
    elseif ($r.Code -eq 0) { Noter 'AVERT' "lire $refNom (code 0, sans FOURNIER)" $r.Code $r.Tout }
    else { Noter 'ECHEC' "lire $refNom" $r.Code $r.Tout }
}

# 16. voir --fenetre-active : le PNG est écrit (sans OCR si l'OCR n'a pas de langue).
$png = $null
$r = Ecran @('voir', '--fenetre-active')
if ($r.Sortie -match 'Image : (.+?\.png)') { $png = $Matches[1] }
if ($r.Code -eq 0 -and $png -and (Test-Path -LiteralPath $png)) {
    Noter 'OK' 'voir --fenetre-active (PNG écrit)' $r.Code $r.Tout
} else {
    $s = Ecran @('voir', '--fenetre-active', '--sans-ocr')
    if ($s.Sortie -match 'Image : (.+?\.png)') { $png = $Matches[1] }
    if ($s.Code -eq 0 -and $png -and (Test-Path -LiteralPath $png)) {
        Noter 'AVERT' 'voir --fenetre-active (PNG écrit sans OCR ; avec OCR : échec)' $r.Code $r.Tout
    } else {
        Noter 'ECHEC' 'voir --fenetre-active' $r.Code ($r.Tout + ' || ' + $s.Tout)
    }
}

# 17. chercher « Valider » sur l'image (AVERT si l'OCR n'a pas de langue).
$r = Ecran @('chercher', 'Valider', '--fenetre-active')
if ($r.Code -eq 0) { Noter 'OK' 'chercher Valider' $r.Code $r.Tout }
elseif ($r.Tout -match '(?i)ocr|langue|language') { Noter 'AVERT' 'chercher Valider (OCR indisponible)' $r.Code $r.Tout }
else { Noter 'ECHEC' 'chercher Valider' $r.Code $r.Tout }

# 18. Garde de propriété : un Bloc-notes lancé HORS ecran est à l'utilisateur.
$avant = @(Get-Process -Name notepad -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
Start-Process notepad | Out-Null
$mot = $null
$fin = (Get-Date).AddSeconds(15)
do {
    Start-Sleep -Milliseconds 500
    $f = Ecran @('fenetres')
    if ($f.Sortie -match 'Bloc-notes') { $mot = 'Bloc-notes' } elseif ($f.Sortie -match 'Notepad') { $mot = 'Notepad' }
} while (-not $mot -and (Get-Date) -lt $fin)
if (-not $mot) {
    Noter 'ECHEC' 'notepad hors ecran (fenêtre introuvable dans fenetres)' $f.Code $f.Tout
} else {
    $p = Ecran @('regard', '--fenetre', $mot, '--sans-memoire')
    $refBloc = Reference $p.Sortie '(?i)document|champ|texte|edit'
    if (-not $refBloc) { $refBloc = Reference $p.Sortie '.' }
    if (-not $refBloc) {
        Noter 'ECHEC' 'notepad hors ecran (aucun eN lu)' $p.Code $p.Tout
    } else {
        $r = Ecran @('cliquer', $refBloc)
        if ($r.Code -eq 1 -and $r.Tout -match '(?i)utilisateur|lecture seule|--dans') {
            Noter 'OK' "cliquer $refBloc dans $mot sans --dans (refusé)" $r.Code $r.Tout
        } else {
            Noter 'ECHEC' "cliquer $refBloc dans $mot sans --dans (devait être refusé, code 1)" $r.Code $r.Tout
        }
        $r = Ecran @('cliquer', $refBloc, '--dans', $mot)
        if ($r.Code -eq 0) { Noter 'OK' "cliquer $refBloc --dans $mot (permis)" $r.Code $r.Tout }
        elseif ($r.Code -eq 1 -and $r.Tout -match '(?i)utilisateur|lecture seule') {
            Noter 'ECHEC' "cliquer $refBloc --dans $mot (refusé malgré --dans)" $r.Code $r.Tout
        } else { Noter 'AVERT' "cliquer $refBloc --dans $mot (permis, geste non abouti)" $r.Code $r.Tout }
    }
}
Get-Process -Name notepad -ErrorAction SilentlyContinue | Where-Object { $avant -notcontains $_.Id } |
    Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 500
$r = Ecran @('fenetre', 'Banc ecran')
if ($r.Code -ne 0) { Noter 'AVERT' 'fenetre Banc ecran (après le Bloc-notes)' $r.Code $r.Tout }

# 19. Le journal ne porte aucune valeur saisie.
$r = Ecran @('journal', '1000')
$fuites = @('FOURNIER', 'éàç', $SecretEssai, $TexteTape) | Where-Object { $r.Sortie.Contains($_) }
if ($r.Code -ne 0) { Noter 'ECHEC' 'journal' $r.Code $r.Tout }
elseif ($fuites) { Noter 'ECHEC' ('journal contient des valeurs saisies : ' + (($fuites | ForEach-Object { if ($_ -eq $SecretEssai) { '<secret>' } else { $_ } }) -join ', ')) $r.Code '' }
else { Noter 'OK' 'journal sans valeur saisie' $r.Code ("{0} ligne(s)" -f (($r.Sortie -split "`r?`n") | Where-Object { $_ }).Count) }

# 20. stop : code 0, cadre retiré.
$r = Ecran @('stop')
$e = Ecran @('etat')
$cadre = Cadre $e.Sortie
if ($r.Code -ne 0) { Noter 'ECHEC' 'stop' $r.Code $r.Tout }
elseif ($cadre -eq 'absent') { Noter 'OK' 'stop (cadre retiré)' $r.Code ($r.Tout + ' || ' + $e.Tout) }
elseif ($cadre -eq 'actif') { Noter 'ECHEC' 'stop (cadre encore actif dans etat)' $r.Code $e.Tout }
else { Noter 'AVERT' 'stop (cadre illisible dans etat)' $r.Code $e.Tout }

# 21. Une action après stop réserve implicitement, puis stop.
$r = Ecran @('cliquer', '@Valider')
$e = Ecran @('etat')
if ($r.Code -ne 0) { Noter 'ECHEC' 'action après stop (réservation implicite)' $r.Code $r.Tout }
elseif ($e.Sortie -match 'e2e' -and (Cadre $e.Sortie) -ne 'absent') { Noter 'OK' 'action après stop (réservation implicite)' $r.Code ($r.Tout + ' || ' + $e.Tout) }
else { Noter 'AVERT' 'action après stop (code 0, réservation illisible dans etat)' $r.Code $e.Tout }
$r = Ecran @('stop')
if ($r.Code -eq 0) { Noter 'OK' 'stop (après réservation implicite)' $r.Code $r.Tout } else { Noter 'ECHEC' 'stop (après réservation implicite)' $r.Code $r.Tout }

# 22. Capture finale et journal, à côté des résultats.
$r = Ecran @('voir', '--sans-ocr')
if ($r.Sortie -match 'Image : (.+?\.png)' -and (Test-Path -LiteralPath $Matches[1])) {
    Copy-Item -LiteralPath $Matches[1] -Destination (Join-Path $dossierSortie 'capture.png') -Force
    Noter 'OK' 'capture finale (capture.png)' $r.Code $r.Tout
} else { Noter 'AVERT' 'capture finale' $r.Code $r.Tout }
$r = Ecran @('journal', '1000')
[System.IO.File]::WriteAllText((Join-Path $dossierSortie 'journal.txt'), $r.Tout.Replace($SecretEssai, '<secret>'), $utf8)

# 23. Rangement : le banc, le service, le dossier d'essai.
Processus-Banc | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
if ($service -and -not $service.HasExited) { Stop-Process -Id $service.Id -Force -ErrorAction SilentlyContinue }
Start-Sleep -Milliseconds 500
if (Sante) { Noter 'ECHEC' 'arrêt du service' '-' "127.0.0.1:$Port répond encore" } else { Noter 'OK' 'arrêt du service' 0 '' }
Remove-Item -LiteralPath $etatEssai -Recurse -Force -ErrorAction SilentlyContinue

Ecrire ('# bilan : OK={0} AVERT={1} ECHEC={2}' -f $compte.OK, $compte.AVERT, $compte.ECHEC)
exit $compte.ECHEC
