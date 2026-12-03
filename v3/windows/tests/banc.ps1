# Banc d'essai de `ecran` sous Windows : une fenêtre WinForms « Banc ecran » aux contrôles connus, que e2e.ps1 pilote.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File banc.ps1
#
# Contrôles (nom UI Automation = AccessibleName, ou le texte affiché) :
#   - champ « Nom » (TextBox) ;
#   - champ secret « Secret » (TextBox, UseSystemPasswordChar : UIA le dit IsPassword) ;
#   - case « Accepter » (CheckBox) ;
#   - liste déroulante « Pays » (ComboBox DropDownList : France, Belgique, Suisse) ;
#   - bouton « Valider » : chaque clic incrémente l'étiquette « clics=N » ;
#   - curseur « Volume » (TrackBar 0 à 10) ;
#   - liste « Liste » (ListBox : Un, Deux, Trois).
# Aucune étiquette ne répète un de ces noms : `@"Nom"` ne désigne qu'un seul élément.
# La fenêtre reste ouverte jusqu'à sa fermeture (croix, alt+F4, ou arrêt du processus).

$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

# La console de powershell.exe n'a rien à faire à l'écran : elle est cachée (seule la fenêtre du banc reste).
try {
    Add-Type -Namespace BancEcran -Name Console -MemberDefinition @'
[System.Runtime.InteropServices.DllImport("kernel32.dll")] public static extern System.IntPtr GetConsoleWindow();
[System.Runtime.InteropServices.DllImport("user32.dll")] public static extern bool ShowWindow(System.IntPtr h, int n);
'@
    $console = [BancEcran.Console]::GetConsoleWindow()
    if ($console -ne [System.IntPtr]::Zero) { [void][BancEcran.Console]::ShowWindow($console, 0) }
} catch {
    # Sans compilateur C# disponible : la console reste visible, le banc marche quand même.
}

[System.Windows.Forms.Application]::EnableVisualStyles()

$form = New-Object System.Windows.Forms.Form
$form.Text = 'Banc ecran'
$form.ClientSize = New-Object System.Drawing.Size(360, 400)
$form.StartPosition = 'CenterScreen'
$form.FormBorderStyle = 'FixedDialog'
$form.MaximizeBox = $false
$form.Font = New-Object System.Drawing.Font('Segoe UI', 10)

function Placer($controle, [int]$y, [int]$hauteur = 28) {
    $controle.Location = New-Object System.Drawing.Point(20, $y)
    $controle.Size = New-Object System.Drawing.Size(320, $hauteur)
    $form.Controls.Add($controle)
}

$nom = New-Object System.Windows.Forms.TextBox
$nom.Name = 'Nom'
$nom.AccessibleName = 'Nom'
Placer $nom 16

$secret = New-Object System.Windows.Forms.TextBox
$secret.Name = 'Secret'
$secret.AccessibleName = 'Secret'
$secret.UseSystemPasswordChar = $true
Placer $secret 56

$accepter = New-Object System.Windows.Forms.CheckBox
$accepter.Name = 'Accepter'
$accepter.Text = 'Accepter'
$accepter.AccessibleName = 'Accepter'
Placer $accepter 96

$pays = New-Object System.Windows.Forms.ComboBox
$pays.Name = 'Pays'
$pays.AccessibleName = 'Pays'
$pays.DropDownStyle = 'DropDownList'
[void]$pays.Items.AddRange(@('France', 'Belgique', 'Suisse'))
Placer $pays 132

$script:clics = 0
$compteur = New-Object System.Windows.Forms.Label
$compteur.Name = 'Clics'
$compteur.Text = 'clics=0'
$compteur.Location = New-Object System.Drawing.Point(140, 178)
$compteur.Size = New-Object System.Drawing.Size(200, 28)
$compteur.TextAlign = 'MiddleLeft'
$form.Controls.Add($compteur)

$valider = New-Object System.Windows.Forms.Button
$valider.Name = 'Valider'
$valider.Text = 'Valider'
$valider.AccessibleName = 'Valider'
$valider.Location = New-Object System.Drawing.Point(20, 176)
$valider.Size = New-Object System.Drawing.Size(110, 32)
$valider.Add_Click({
    $script:clics++
    $compteur.Text = "clics=$($script:clics)"
})
$form.Controls.Add($valider)

$volume = New-Object System.Windows.Forms.TrackBar
$volume.Name = 'Volume'
$volume.AccessibleName = 'Volume'
$volume.Minimum = 0
$volume.Maximum = 10
$volume.TickFrequency = 1
$volume.Value = 2
Placer $volume 220 45

$liste = New-Object System.Windows.Forms.ListBox
$liste.Name = 'Liste'
$liste.AccessibleName = 'Liste'
[void]$liste.Items.AddRange(@('Un', 'Deux', 'Trois'))
Placer $liste 276 100

$form.Add_Shown({ $form.Activate(); $nom.Focus() })
[System.Windows.Forms.Application]::Run($form)
