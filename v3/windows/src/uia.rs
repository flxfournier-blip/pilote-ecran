//! Lecteur UI Automation (MODULE « lecture » — agent A). Signatures FIXÉES par le socle.
//!
//! Un fil dédié porte TOUS les objets COM (initialisé `COINIT_MULTITHREADED`, `CUIAutomation8` sinon `CUIAutomation`) :
//! les éléments UIA ne sortent jamais de ce fil. Les autres modules lui parlent par `Uia` (canal std + réponse
//! `tokio::sync::oneshot`). Chaque demande est bornée dans le temps ; une appli qui ne répond pas ne bloque pas le
//! service (UIA a ses propres délais : `IUIAutomation2::SetConnectionTimeout`/`SetTransactionTimeout` si dispo).
//!
//! Ce que le fil garde : la table `clé → IUIAutomationElement` de la dernière lecture de chaque fenêtre (pour agir
//! sur un `eN` sans tout relire) ; une clé absente se recherche en relisant la fenêtre.
//!
//! Lecture d'une fenêtre (`arbre`) : `ElementFromHandle(hwnd)`, parcours par `CacheRequest` (Name, ControlType,
//! BoundingRectangle, IsEnabled, HasKeyboardFocus, IsOffscreen, IsPassword, AutomationId, ClassName, RuntimeId,
//! IsKeyboardFocusable, Value.Value, Value.IsReadOnly, Toggle.ToggleState, ExpandCollapse.ExpandCollapseState,
//! SelectionItem.IsSelected, RangeValue.Value, LegacyIAccessible.State, motifs disponibles) avec le
//! `ControlViewWalker` (ou `FindAllBuildCache(TreeScope_Subtree, TrueCondition)` sur la vue « contrôle »), borné à
//! `max_noeuds` et à l'échéance (→ `tronque`). Rôle = `UIA_*ControlTypeId` traduit en français (voir `Noeud::role`).
//! Secret (`IsPassword`) : valeur jamais lue, état « secret ». Chromium/Edge n'exposent leur arbre qu'à la demande :
//! si une fenêtre `Chrome_WidgetWin_1` rend moins de 5 nœuds, relire une fois après 300 ms.
//!
//! Liste des fenêtres (`fenetres`) : `EnumWindows`, visibles, non « cloaked » (`DwmGetWindowAttribute
//! DWMWA_CLOAKED`), sans `WS_EX_TOOLWINDOW` sauf titre non vide, titre non vide ou classe connue ; ordre
//! d'empilement (EnumWindows rend du haut vers le bas → `z`) ; processus par `QueryFullProcessImageNameW` ;
//! boîte par `DwmGetWindowAttribute(DWMWA_EXTENDED_FRAME_BOUNDS)` (sans l'ombre invisible), sinon `GetWindowRect`.
//! Les fenêtres du cadre du pilote (classe `PiloteEcranCadre`) sont exclues.
//!
//! Comment c'est fait :
//! - parcours en profondeur, dans l'ordre du document : UN aller-retour par nœud (`BuildUpdatedCache` portée
//!   « élément + enfants », filtre « vue contrôle ») rend ses enfants avec toutes leurs propriétés ; avant chaque
//!   appel, le délai de transaction d'UIA est réglé sur ce qui reste de l'échéance (une appli figée coûte au plus
//!   l'échéance, jamais davantage) ; les enfants des barres de défilement, curseurs, séparateurs ne sont pas lus ;
//! - les ACTIONS (Invoke, Toggle, SetValue…) partent d'un fil d'appel jetable du même MTA, attendu au plus
//!   `DELAI_ACTION` : un Invoke qui ouvre une boîte modale ne rend la main qu'à sa fermeture (Win32), le fil UIA reste
//!   libre de lire cette boîte ; au-delà du délai, c'est « peut-être parti » (jamais rejoué) ;
//! - `fenetres` ne touche pas à COM : elle tourne sur un fil bloquant de tokio, sans attendre une lecture en cours ;
//!   titre lu par `InternalGetWindowText` (aucun message : une appli figée ne bloque pas la liste) ; la barre des
//!   tâches (fenêtre-outil sans titre) est gardée sous le titre « Barre des tâches » ; les calques traversables
//!   (`WS_EX_LAYERED | WS_EX_TRANSPARENT`) sont écartés ; une appli UWP est dite par son processus (pas
//!   `ApplicationFrameHost.exe`) ;
//! - clé d'un élément : `0x<hwnd>:<RuntimeId en hexa séparé par des points>` ; sans RuntimeId, le chemin d'indices
//!   depuis la racine (`0x<hwnd>:~0.3.1`) ou le point visé (`0x<hwnd>:@x,y`).

#![allow(dead_code)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;
use windows::core::{w, Interface, BOOL, BSTR, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    SafeArrayAccessData, SafeArrayDestroy, SafeArrayGetDim, SafeArrayGetLBound, SafeArrayGetUBound,
    SafeArrayUnaccessData,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::System::Variant::{
    VariantClear, VARENUM, VARIANT, VT_ARRAY, VT_BOOL, VT_BSTR, VT_I2, VT_I4, VT_I8, VT_INT, VT_R4, VT_R8, VT_UI1,
    VT_UI2, VT_UI4, VT_UINT,
};
use windows::Win32::UI::Accessibility as ua;
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, ExpandCollapseState_Collapsed, ExpandCollapseState_Expanded,
    ExpandCollapseState_LeafNode, ExpandCollapseState_PartiallyExpanded, IUIAutomation, IUIAutomation2,
    IUIAutomationCacheRequest, IUIAutomationCondition, IUIAutomationElement, IUIAutomationElementArray,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationRangeValuePattern, IUIAutomationScrollItemPattern, IUIAutomationScrollPattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTextPattern, IUIAutomationTogglePattern, IUIAutomationTreeWalker,
    IUIAutomationValuePattern, ScrollAmount_NoAmount, ScrollAmount_SmallDecrement, ScrollAmount_SmallIncrement,
    TreeScope, TreeScope_Children, TreeScope_Descendants, TreeScope_Element, UIA_PATTERN_ID, UIA_PROPERTY_ID,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetAncestor, GetClassNameW, GetForegroundWindow, GetWindowLongW, GetWindowRect,
    GetWindowThreadProcessId, InternalGetWindowText, IsIconic, IsWindow, IsWindowVisible, WindowFromPoint, GA_ROOT,
    GWL_EXSTYLE,
};

use crate::modele::{Fenetre, Hwnd, Noeud};

/// Une action UIA sur un élément (les primitives du barreau A1 ; l'orchestration est dans `actions`).
#[derive(Clone, Debug, PartialEq)]
pub enum ActionUia {
    /// InvokePattern.Invoke (bouton, lien, élément de menu).
    Invoquer,
    /// TogglePattern.Toggle (case à cocher, bouton bascule).
    Basculer,
    /// ValuePattern.SetValue (champ) — refusé sur un secret si l'appelant ne l'a pas voulu ; jamais journalisé.
    Valeur(String),
    /// SelectionItemPattern.Select (élément de liste, onglet, radio).
    Selectionner,
    /// ExpandCollapsePattern.Expand / Collapse.
    Deplier,
    Replier,
    /// RangeValuePattern.SetValue (curseur, compteur).
    Regler(f64),
    /// ScrollItemPattern.ScrollIntoView.
    MontrerDansVue,
    /// SetFocus.
    Focus,
    /// Liste déroulante : déplier, trouver l'option par libellé (normalisé), la sélectionner, replier.
    ChoisirOption(String),
    /// ScrollPattern.Scroll sur l'élément ou son plus proche ancêtre défilable ; `pas` > 0 = vers le bas/la droite.
    Defiler {
        horizontal: bool,
        pas: i32,
    },
    /// LegacyIAccessiblePattern.DoDefaultAction (dernier recours pour un clic sans InvokePattern).
    ActionParDefaut,
}

/// Échec d'une action UIA.
#[derive(Clone, Debug, PartialEq)]
pub enum ErreurUia {
    /// Rien n'est parti : élément disparu, motif non pris en charge, élément désactivé. Le barreau suivant peut agir.
    RienParti(String),
    /// L'appel est parti et a échoué ou expiré : on ne sait pas. JAMAIS rejoué.
    PeutEtre(String),
}

/// La poignée du fil UIA (clonable, `Send + Sync`).
#[derive(Clone)]
pub struct Uia {
    tx: std::sync::mpsc::Sender<Demande>,
}

type Rep<T> = oneshot::Sender<T>;

/// Les demandes au fil UIA (privé : l'API publique est la seule interface).
/// `(min, max, position)` d'un curseur Win32 natif.
type BornesCurseur = (i64, i64, i64);

enum Demande {
    Arbre { hwnd: Hwnd, max: usize, echeance_ms: u64, rep: Rep<Result<(Vec<Noeud>, bool), String>> },
    Relire { cle: String, rep: Rep<Result<Option<Noeud>, String>> },
    AuPoint { x: i32, y: i32, rep: Rep<Result<Option<Noeud>, String>> },
    Contient { ancetre: String, cle: String, rep: Rep<Result<bool, String>> },
    Agir { cle: String, action: ActionUia, rep: Rep<Result<String, ErreurUia>> },
    Texte { cle: String, max: usize, rep: Rep<Result<String, String>> },
    Focus { rep: Rep<Result<Option<Noeud>, String>> },
    LongueurSecret { cle: String, rep: Rep<Result<Option<usize>, String>> },
    PositionCurseur { cle: String, rep: Rep<Result<Option<BornesCurseur>, String>> },
    Arret,
}

// ---------------------------------------------------------------------------------------------------------------
// Délais et bornes

/// Délai de connexion d'UIA à une appli (première demande).
const DELAI_CONNEXION_MS: u32 = 1500;
/// Délai d'une lecture isolée (relire, au point, focus, préalables d'une action).
const DELAI_LECTURE_MS: u32 = 3000;
/// Délai de lecture d'un texte complet (un document, un terminal).
const DELAI_TEXTE_MS: u32 = 8000;
const DELAI_MIN_MS: u32 = 200;
const DELAI_MAX_MS: u32 = 10_000;
/// Attente d'un appel d'action (Invoke, Toggle…) avant de le dire « peut-être parti ».
const DELAI_ACTION: Duration = Duration::from_secs(4);
/// Au plus tant de fils d'appel encore bloqués dans des applis figées ; au-delà, on refuse d'en lancer d'autres.
const APPELS_EN_VOL_MAX: usize = 4;
/// Profondeur maximale lue (un arbre pathologique ne fait pas tourner le fil sans fin).
const PROFONDEUR_MAX: u16 = 64;
/// Relecture d'une fenêtre pour retrouver une clé absente de la table.
const RECHERCHE_MAX_NOEUDS: usize = 8000;
const RECHERCHE_ECHEANCE_MS: u64 = 4000;
/// Une table plus récente que ça qui n'a pas la clé : l'élément n'existe plus (pas de relecture).
const TABLE_FRAICHE: Duration = Duration::from_millis(1500);
/// Fenêtres dont on garde la table (les plus anciennes lues sont oubliées).
const TABLES_MAX: usize = 24;
/// Éléments vus hors d'un arbre (au point, focus) gardés pour `contient`/`agir`.
const HORS_ARBRE_MAX: usize = 256;
/// Options lues au plus dans une liste déroulante.
const OPTIONS_MAX: usize = 2000;
/// Texte complet rendu au plus (caractères).
const TEXTE_MAX: usize = 2_000_000;
/// Attentes côté service (le fil traite les demandes une à une).
const ATTENTE_MARGE: Duration = Duration::from_secs(15);
const ATTENTE_LECTURE: Duration = Duration::from_secs(20);
const ATTENTE_TEXTE: Duration = Duration::from_secs(30);
const ATTENTE_ACTION: Duration = Duration::from_secs(45);

/// Ce que le cache rapporte de chaque nœud.
const PROPRIETES: [UIA_PROPERTY_ID; 29] = [
    ua::UIA_NamePropertyId,
    ua::UIA_ControlTypePropertyId,
    ua::UIA_BoundingRectanglePropertyId,
    ua::UIA_IsEnabledPropertyId,
    ua::UIA_HasKeyboardFocusPropertyId,
    ua::UIA_IsOffscreenPropertyId,
    ua::UIA_IsPasswordPropertyId,
    ua::UIA_AutomationIdPropertyId,
    ua::UIA_ClassNamePropertyId,
    ua::UIA_RuntimeIdPropertyId,
    ua::UIA_IsKeyboardFocusablePropertyId,
    ua::UIA_NativeWindowHandlePropertyId,
    ua::UIA_ValueValuePropertyId,
    ua::UIA_ValueIsReadOnlyPropertyId,
    ua::UIA_ToggleToggleStatePropertyId,
    ua::UIA_ExpandCollapseExpandCollapseStatePropertyId,
    ua::UIA_SelectionItemIsSelectedPropertyId,
    ua::UIA_RangeValueValuePropertyId,
    ua::UIA_LegacyIAccessibleStatePropertyId,
    ua::UIA_IsInvokePatternAvailablePropertyId,
    ua::UIA_IsTogglePatternAvailablePropertyId,
    ua::UIA_IsValuePatternAvailablePropertyId,
    ua::UIA_IsSelectionItemPatternAvailablePropertyId,
    ua::UIA_IsExpandCollapsePatternAvailablePropertyId,
    ua::UIA_IsRangeValuePatternAvailablePropertyId,
    ua::UIA_IsScrollPatternAvailablePropertyId,
    ua::UIA_IsScrollItemPatternAvailablePropertyId,
    ua::UIA_IsTextPatternAvailablePropertyId,
    ua::UIA_IsLegacyIAccessiblePatternAvailablePropertyId,
];

/// Motifs disponibles → leur nom dans `Noeud::motifs`.
const MOTIFS: [(UIA_PROPERTY_ID, &str); 10] = [
    (ua::UIA_IsInvokePatternAvailablePropertyId, "invoke"),
    (ua::UIA_IsTogglePatternAvailablePropertyId, "toggle"),
    (ua::UIA_IsValuePatternAvailablePropertyId, "value"),
    (ua::UIA_IsSelectionItemPatternAvailablePropertyId, "selection_item"),
    (ua::UIA_IsExpandCollapsePatternAvailablePropertyId, "expand"),
    (ua::UIA_IsRangeValuePatternAvailablePropertyId, "range"),
    (ua::UIA_IsScrollPatternAvailablePropertyId, "scroll"),
    (ua::UIA_IsScrollItemPatternAvailablePropertyId, "scroll_item"),
    (ua::UIA_IsTextPatternAvailablePropertyId, "text"),
    (ua::UIA_IsLegacyIAccessiblePatternAvailablePropertyId, "legacy"),
];

// Les constantes de `logique` (pures, testées partout) sont bien celles de l'API : vérifié à la compilation.
const _: () = {
    use logique as l;
    assert!(l::BOUTON == ua::UIA_ButtonControlTypeId.0);
    assert!(l::CALENDRIER == ua::UIA_CalendarControlTypeId.0);
    assert!(l::CASE == ua::UIA_CheckBoxControlTypeId.0);
    assert!(l::LISTE_DEROULANTE == ua::UIA_ComboBoxControlTypeId.0);
    assert!(l::CHAMP == ua::UIA_EditControlTypeId.0);
    assert!(l::LIEN == ua::UIA_HyperlinkControlTypeId.0);
    assert!(l::IMAGE == ua::UIA_ImageControlTypeId.0);
    assert!(l::ELEMENT_LISTE == ua::UIA_ListItemControlTypeId.0);
    assert!(l::LISTE == ua::UIA_ListControlTypeId.0);
    assert!(l::MENU == ua::UIA_MenuControlTypeId.0);
    assert!(l::BARRE_MENUS == ua::UIA_MenuBarControlTypeId.0);
    assert!(l::ELEMENT_MENU == ua::UIA_MenuItemControlTypeId.0);
    assert!(l::PROGRESSION == ua::UIA_ProgressBarControlTypeId.0);
    assert!(l::RADIO == ua::UIA_RadioButtonControlTypeId.0);
    assert!(l::DEFILEMENT == ua::UIA_ScrollBarControlTypeId.0);
    assert!(l::CURSEUR == ua::UIA_SliderControlTypeId.0);
    assert!(l::COMPTEUR == ua::UIA_SpinnerControlTypeId.0);
    assert!(l::BARRE_ETAT == ua::UIA_StatusBarControlTypeId.0);
    assert!(l::ONGLETS == ua::UIA_TabControlTypeId.0);
    assert!(l::ONGLET == ua::UIA_TabItemControlTypeId.0);
    assert!(l::TEXTE == ua::UIA_TextControlTypeId.0);
    assert!(l::BARRE_OUTILS == ua::UIA_ToolBarControlTypeId.0);
    assert!(l::INFOBULLE == ua::UIA_ToolTipControlTypeId.0);
    assert!(l::ARBRE == ua::UIA_TreeControlTypeId.0);
    assert!(l::ELEMENT_ARBRE == ua::UIA_TreeItemControlTypeId.0);
    assert!(l::PERSONNALISE == ua::UIA_CustomControlTypeId.0);
    assert!(l::GROUPE == ua::UIA_GroupControlTypeId.0);
    assert!(l::POUCE == ua::UIA_ThumbControlTypeId.0);
    assert!(l::GRILLE == ua::UIA_DataGridControlTypeId.0);
    assert!(l::ELEMENT_DONNEES == ua::UIA_DataItemControlTypeId.0);
    assert!(l::DOCUMENT == ua::UIA_DocumentControlTypeId.0);
    assert!(l::BOUTON_PARTAGE == ua::UIA_SplitButtonControlTypeId.0);
    assert!(l::FENETRE == ua::UIA_WindowControlTypeId.0);
    assert!(l::VOLET == ua::UIA_PaneControlTypeId.0);
    assert!(l::EN_TETE == ua::UIA_HeaderControlTypeId.0);
    assert!(l::ELEMENT_EN_TETE == ua::UIA_HeaderItemControlTypeId.0);
    assert!(l::TABLEAU == ua::UIA_TableControlTypeId.0);
    assert!(l::BARRE_TITRE == ua::UIA_TitleBarControlTypeId.0);
    assert!(l::SEPARATEUR == ua::UIA_SeparatorControlTypeId.0);
    assert!(l::ZOOM_SEMANTIQUE == ua::UIA_SemanticZoomControlTypeId.0);
    assert!(l::BARRE_APPLI == ua::UIA_AppBarControlTypeId.0);
    assert!(l::UIA_E_ELEMENTNOTENABLED == ua::UIA_E_ELEMENTNOTENABLED);
    assert!(l::UIA_E_ELEMENTNOTAVAILABLE == ua::UIA_E_ELEMENTNOTAVAILABLE);
    assert!(l::UIA_E_NOCLICKABLEPOINT == ua::UIA_E_NOCLICKABLEPOINT);
    assert!(l::UIA_E_NOTSUPPORTED == ua::UIA_E_NOTSUPPORTED);
    assert!(l::UIA_E_INVALIDOPERATION == ua::UIA_E_INVALIDOPERATION);
    assert!(l::UIA_E_TIMEOUT == ua::UIA_E_TIMEOUT);
    assert!(l::E_INVALIDARG == windows::Win32::Foundation::E_INVALIDARG.0 as u32);
    assert!(l::E_NOTIMPL == windows::Win32::Foundation::E_NOTIMPL.0 as u32);
    assert!(l::E_ACCESSDENIED == windows::Win32::Foundation::E_ACCESSDENIED.0 as u32);
    assert!(l::E_FAIL == windows::Win32::Foundation::E_FAIL.0 as u32);
    assert!(l::RPC_E_DISCONNECTED == windows::Win32::Foundation::RPC_E_DISCONNECTED.0 as u32);
    assert!(l::CO_E_OBJNOTCONNECTED == windows::Win32::Foundation::CO_E_OBJNOTCONNECTED.0 as u32);
    assert!(l::STATE_SYSTEM_CHECKED == windows::Win32::UI::WindowsAndMessaging::STATE_SYSTEM_CHECKED);
    assert!(l::STATE_SYSTEM_MIXED == windows::Win32::UI::WindowsAndMessaging::STATE_SYSTEM_MIXED);
    assert!(l::STATE_SYSTEM_READONLY == windows::Win32::UI::WindowsAndMessaging::STATE_SYSTEM_READONLY);
    assert!(l::STATE_SYSTEM_PROTECTED == windows::Win32::UI::WindowsAndMessaging::STATE_SYSTEM_PROTECTED);
    assert!(l::WS_EX_TRANSPARENT == windows::Win32::UI::WindowsAndMessaging::WS_EX_TRANSPARENT.0);
    assert!(l::WS_EX_TOOLWINDOW == windows::Win32::UI::WindowsAndMessaging::WS_EX_TOOLWINDOW.0);
    assert!(l::WS_EX_LAYERED == windows::Win32::UI::WindowsAndMessaging::WS_EX_LAYERED.0);
    assert!(l::DEPLIE_REPLIE == ExpandCollapseState_Collapsed.0);
    assert!(l::DEPLIE_DEPLIE == ExpandCollapseState_Expanded.0);
    assert!(l::DEPLIE_PARTIEL == ExpandCollapseState_PartiallyExpanded.0);
    assert!(l::DEPLIE_FEUILLE == ExpandCollapseState_LeafNode.0);
    assert!(l::BASCULE_DECOCHE == ua::ToggleState_Off.0);
    assert!(l::BASCULE_COCHE == ua::ToggleState_On.0);
    assert!(l::BASCULE_MIXTE == ua::ToggleState_Indeterminate.0);
};

// ---------------------------------------------------------------------------------------------------------------
// L'API publique (côté service, asynchrone)

/// Pourquoi une demande au fil UIA n'a pas eu de réponse.
enum Panne {
    Arrete,
    Perdue,
    Expiree(Duration),
}

impl Panne {
    fn message(&self) -> String {
        match self {
            Panne::Arrete => "UI Automation : le fil de lecture est arrêté (relance le service)".into(),
            Panne::Perdue => "UI Automation : la demande s'est perdue (erreur interne du fil de lecture)".into(),
            Panne::Expiree(d) => {
                format!("UI Automation : pas de réponse en {} s (une appli bloque la lecture ?)", d.as_secs())
            }
        }
    }
}

impl Uia {
    /// Démarre le fil UIA (COM, objet `CUIAutomation`). Erreur si UIA est indisponible.
    pub fn demarrer() -> Result<Uia, String> {
        let (tx, rx) = mpsc::channel::<Demande>();
        let (tx_init, rx_init) = mpsc::channel::<Result<(), String>>();
        std::thread::Builder::new()
            .name("uia".into())
            .spawn(move || principal(rx, tx_init))
            .map_err(|e| format!("fil UI Automation non lancé : {e}"))?;
        match rx_init.recv_timeout(Duration::from_secs(15)) {
            Ok(Ok(())) => Ok(Uia { tx }),
            Ok(Err(m)) => Err(m),
            Err(_) => Err("UI Automation ne s'est pas initialisé en 15 s".into()),
        }
    }

    /// Arrête le fil UIA (les demandes suivantes échouent).
    pub fn arreter(&self) {
        let _ = self.tx.send(Demande::Arret);
    }

    async fn demander<T>(&self, attente: Duration, faire: impl FnOnce(Rep<T>) -> Demande) -> Result<T, Panne> {
        let (tx, rx) = oneshot::channel();
        self.tx.send(faire(tx)).map_err(|_| Panne::Arrete)?;
        match tokio::time::timeout(attente, rx).await {
            Ok(Ok(v)) => Ok(v),
            Ok(Err(_)) => Err(Panne::Perdue),
            Err(_) => Err(Panne::Expiree(attente)),
        }
    }

    /// Toutes les fenêtres de premier niveau, de la plus en avant (z = 0) à la plus en arrière.
    /// `a_agent` est laissé à `false` (le service le pose).
    pub async fn fenetres(&self) -> Result<Vec<Fenetre>, String> {
        tokio::task::spawn_blocking(lister_fenetres).await.map_err(|e| format!("liste des fenêtres : {e}"))
    }

    /// L'arbre d'une fenêtre (ordre de document, profondeur), au plus `max_noeuds`, avant `echeance_ms`.
    /// Rend `(noeuds, tronque)`. Les `id` sont vides (le Registre les pose).
    pub async fn arbre(&self, hwnd: Hwnd, max_noeuds: usize, echeance_ms: u64) -> Result<(Vec<Noeud>, bool), String> {
        let attente = Duration::from_millis(echeance_ms) + ATTENTE_MARGE;
        self.demander(attente, |rep| Demande::Arbre { hwnd, max: max_noeuds, echeance_ms, rep })
            .await
            .map_err(|p| p.message())?
    }

    /// L'élément tel qu'il est À L'INSTANT (pas de cache) ; `None` = disparu.
    pub async fn relire(&self, cle: &str) -> Result<Option<Noeud>, String> {
        let cle = cle.to_string();
        self.demander(ATTENTE_LECTURE, |rep| Demande::Relire { cle, rep }).await.map_err(|p| p.message())?
    }

    /// L'élément le plus profond sous un point écran (`ElementFromPoint`) — pour vérifier qu'un clic à la souris
    /// tombera bien sur la cible (hit-test) ; avec sa fenêtre de premier niveau (`GetAncestor(GA_ROOT)`).
    pub async fn au_point(&self, x: i32, y: i32) -> Result<Option<Noeud>, String> {
        self.demander(ATTENTE_LECTURE, |rep| Demande::AuPoint { x, y, rep }).await.map_err(|p| p.message())?
    }

    /// `cle` est-elle `ancetre` ou l'un de ses descendants ? (hit-test : le point peut tomber sur le texte d'un bouton)
    pub async fn contient(&self, ancetre: &str, cle: &str) -> Result<bool, String> {
        let (ancetre, cle) = (ancetre.to_string(), cle.to_string());
        self.demander(ATTENTE_LECTURE, |rep| Demande::Contient { ancetre, cle, rep }).await.map_err(|p| p.message())?
    }

    /// Exécute une primitive UIA sur l'élément ; rend ce qui a été fait (« Invoke », « Toggle → coché »…).
    pub async fn agir(&self, cle: &str, action: ActionUia) -> Result<String, ErreurUia> {
        let cle = cle.to_string();
        match self.demander(ATTENTE_ACTION, |rep| Demande::Agir { cle, action, rep }).await {
            Ok(r) => r,
            Err(Panne::Arrete) => Err(ErreurUia::RienParti(Panne::Arrete.message())),
            Err(p) => Err(ErreurUia::PeutEtre(format!(
                "{} : l'action est peut-être partie, relis l'écran avant tout",
                p.message()
            ))),
        }
    }

    /// Le texte complet d'un élément : TextPattern (document entier, borné à `max` caractères, la FIN pour un
    /// terminal), sinon Value, sinon Name (+ HelpText). Erreur sur un secret.
    pub async fn texte(&self, cle: &str, max: usize) -> Result<String, String> {
        let cle = cle.to_string();
        self.demander(ATTENTE_TEXTE, |rep| Demande::Texte { cle, max, rep }).await.map_err(|p| p.message())?
    }

    /// La LONGUEUR (unités UTF-16) du texte d'un champ secret, sans jamais lire le texte : `WM_GETTEXTLENGTH` sur la
    /// fenêtre native du champ (un champ Win32 / WinForms). `None` : pas de fenêtre native, ou appli qui ne répond pas.
    pub async fn longueur_secret(&self, cle: &str) -> Result<Option<usize>, String> {
        let cle = cle.to_string();
        self.demander(ATTENTE_LECTURE, |rep| Demande::LongueurSecret { cle, rep }).await.map_err(|p| p.message())?
    }

    /// Un curseur Win32 natif (`msctls_trackbar32`, WinForms compris) : `(min, max, position)` lus par ses messages
    /// (`TBM_GETRANGEMIN/MAX`, `TBM_GETPOS`, sans pointeur). `None` : pas un curseur natif. UI Automation n'en donne
    /// parfois qu'un pourcentage.
    pub async fn position_curseur(&self, cle: &str) -> Result<Option<(i64, i64, i64)>, String> {
        let cle = cle.to_string();
        self.demander(ATTENTE_LECTURE, |rep| Demande::PositionCurseur { cle, rep }).await.map_err(|p| p.message())?
    }

    /// L'élément qui a le focus clavier.
    pub async fn focus(&self) -> Result<Option<Noeud>, String> {
        self.demander(ATTENTE_LECTURE, |rep| Demande::Focus { rep }).await.map_err(|p| p.message())?
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Outils COM

/// Un VARIANT rendu par UIA, libéré (`VariantClear`) quand on le lâche : BSTR, tableau ou interface compris.
struct Var(VARIANT);

impl Drop for Var {
    fn drop(&mut self) {
        // SAFETY: le VARIANT nous appartient (rendu par UIA ou mis à zéro) ; VariantClear libère ce qu'il porte.
        unsafe {
            let _ = VariantClear(&mut self.0);
        }
    }
}

impl Var {
    /// Une propriété lue dans le cache local de l'élément (aucun aller-retour vers l'appli).
    fn cache(el: &IUIAutomationElement, id: UIA_PROPERTY_ID) -> Option<Var> {
        // SAFETY: appel COM sur le fil de l'élément ; le VARIANT rendu nous appartient (libéré par `Drop`).
        unsafe { el.GetCachedPropertyValue(id) }.ok().map(Var)
    }

    fn vt(&self) -> VARENUM {
        // SAFETY: `vt` est toujours initialisé (VARIANT rendu par UIA ou mis à zéro).
        unsafe { self.0.Anonymous.Anonymous.vt }
    }

    fn booleen(&self) -> Option<bool> {
        if self.vt() != VT_BOOL {
            return None;
        }
        // SAFETY: le type annoncé est VT_BOOL : `boolVal` est le membre actif.
        Some(unsafe { self.0.Anonymous.Anonymous.Anonymous.boolVal.0 } != 0)
    }

    fn entier(&self) -> Option<i64> {
        // SAFETY: chaque membre n'est lu que si `vt` annonce ce type.
        unsafe {
            let u = &self.0.Anonymous.Anonymous.Anonymous;
            match self.vt() {
                VT_I4 | VT_INT => Some(i64::from(u.lVal)),
                VT_UI4 | VT_UINT => Some(i64::from(u.ulVal)),
                VT_I2 => Some(i64::from(u.iVal)),
                VT_UI2 => Some(i64::from(u.uiVal)),
                VT_UI1 => Some(i64::from(u.bVal)),
                VT_I8 => Some(u.llVal),
                _ => None,
            }
        }
    }

    fn reel(&self) -> Option<f64> {
        match self.vt() {
            // SAFETY: le type annoncé est VT_R8 / VT_R4 : membre actif.
            VT_R8 => Some(unsafe { self.0.Anonymous.Anonymous.Anonymous.dblVal }),
            // SAFETY: idem.
            VT_R4 => Some(f64::from(unsafe { self.0.Anonymous.Anonymous.Anonymous.fltVal })),
            _ => self.entier().map(|i| i as f64),
        }
    }

    fn texte(&self) -> Option<String> {
        if self.vt() != VT_BSTR {
            return None;
        }
        // SAFETY: le type annoncé est VT_BSTR : `bstrVal` est un BSTR valide (ou nul) possédé par le VARIANT ; on le
        // lit sans le prendre (VariantClear le libérera).
        let b: &BSTR = unsafe { &self.0.Anonymous.Anonymous.Anonymous.bstrVal };
        Some(b.to_string())
    }

    fn entiers(&self) -> Option<Vec<i32>> {
        if self.vt() != (VT_ARRAY | VT_I4) {
            return None;
        }
        // SAFETY: le type annoncé est VT_ARRAY|VT_I4 : `parray` est un SAFEARRAY d'entiers possédé par le VARIANT.
        let psa = unsafe { self.0.Anonymous.Anonymous.Anonymous.parray };
        entiers_de_tableau(psa)
    }
}

/// Un SAFEARRAY rendu par UIA qui nous appartient (`GetRuntimeId`), détruit quand on le lâche.
struct Tableau(*mut SAFEARRAY);

impl Drop for Tableau {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: tableau rendu par UIA à l'appelant, détruit une seule fois.
            unsafe {
                let _ = SafeArrayDestroy(self.0);
            }
        }
    }
}

/// Les entiers d'un SAFEARRAY à une dimension d'entiers 32 bits (un RuntimeId).
fn entiers_de_tableau(psa: *const SAFEARRAY) -> Option<Vec<i32>> {
    if psa.is_null() {
        return None;
    }
    // SAFETY: `psa` est non nul et vit le temps de l'appel ; dimension et taille des éléments vérifiées avant de lire ;
    // l'accès aux données est encadré par SafeArrayAccessData / SafeArrayUnaccessData.
    unsafe {
        if SafeArrayGetDim(psa) != 1 || (*psa).cbElements != 4 {
            return None;
        }
        let bas = i64::from(SafeArrayGetLBound(psa, 1).ok()?);
        let haut = i64::from(SafeArrayGetUBound(psa, 1).ok()?);
        let n = usize::try_from(haut - bas + 1).unwrap_or(0).min(64);
        if n == 0 {
            return Some(vec![]);
        }
        let mut donnees: *mut c_void = std::ptr::null_mut();
        SafeArrayAccessData(psa, &mut donnees).ok()?;
        let v = if donnees.is_null() { vec![] } else { std::slice::from_raw_parts(donnees as *const i32, n).to_vec() };
        let _ = SafeArrayUnaccessData(psa);
        Some(v)
    }
}

/// Le RuntimeId d'un élément : depuis son cache s'il y est, sinon demandé à l'appli.
fn runtime_id(el: &IUIAutomationElement) -> Vec<i32> {
    if let Some(v) = Var::cache(el, ua::UIA_RuntimeIdPropertyId).and_then(|v| v.entiers()) {
        if !v.is_empty() {
            return v;
        }
    }
    // SAFETY: appel COM sur le fil de l'élément ; le tableau rendu appartient à l'appelant (détruit par `Tableau`).
    match unsafe { el.GetRuntimeId() } {
        Ok(p) => {
            let t = Tableau(p);
            entiers_de_tableau(t.0).unwrap_or_default()
        }
        Err(_) => vec![],
    }
}

/// Toutes les propriétés d'un élément, lues dans son cache (rempli par un `BuildCache`).
fn lire_proprietes(el: &IUIAutomationElement) -> logique::Proprietes {
    // SAFETY: lectures du cache local de l'élément (aucun aller-retour vers l'appli) ; chaque BSTR est libéré par son
    // Drop. Une propriété absente du cache rend une erreur : valeur par défaut.
    let mut p = unsafe {
        logique::Proprietes {
            nom: el.CachedName().map(|b| b.to_string()).unwrap_or_default(),
            type_controle: el.CachedControlType().map(|t| t.0).unwrap_or(0),
            boite: el.CachedBoundingRectangle().ok().and_then(|r| logique::boite_de(r.left, r.top, r.right, r.bottom)),
            actif: el.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(true),
            focus: el.CachedHasKeyboardFocus().map(|b| b.as_bool()).unwrap_or(false),
            hors_vue: el.CachedIsOffscreen().map(|b| b.as_bool()).unwrap_or(false),
            mot_de_passe: el.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(false),
            automation_id: el.CachedAutomationId().map(|b| b.to_string()).unwrap_or_default(),
            classe: el.CachedClassName().map(|b| b.to_string()).unwrap_or_default(),
            focalisable: el.CachedIsKeyboardFocusable().map(|b| b.as_bool()).unwrap_or(false),
            hwnd_natif: el.CachedNativeWindowHandle().map(|h| h.0 as Hwnd).unwrap_or(0),
            ..Default::default()
        }
    };
    p.runtime_id = runtime_id(el);
    for (id, nom) in MOTIFS {
        if Var::cache(el, id).and_then(|v| v.booleen()).unwrap_or(false) {
            p.motifs.push(nom);
        }
    }
    // Les propriétés d'un motif ne valent que si le motif est là (sinon UIA rend sa valeur par défaut).
    if p.a_motif("legacy") {
        p.etat_legacy =
            Var::cache(el, ua::UIA_LegacyIAccessibleStatePropertyId).and_then(|v| v.entier()).map(|x| x as u32);
    }
    if p.a_motif("toggle") {
        p.bascule = Var::cache(el, ua::UIA_ToggleToggleStatePropertyId).and_then(|v| v.entier()).map(|x| x as i32);
    }
    if p.a_motif("expand") {
        p.deplie = Var::cache(el, ua::UIA_ExpandCollapseExpandCollapseStatePropertyId)
            .and_then(|v| v.entier())
            .map(|x| x as i32);
    }
    if p.a_motif("selection_item") {
        p.selectionne = Var::cache(el, ua::UIA_SelectionItemIsSelectedPropertyId).and_then(|v| v.booleen());
    }
    if p.a_motif("range") {
        p.plage = Var::cache(el, ua::UIA_RangeValueValuePropertyId).and_then(|v| v.reel());
    }
    if p.a_motif("value") {
        p.lecture_seule = Var::cache(el, ua::UIA_ValueIsReadOnlyPropertyId).and_then(|v| v.booleen());
        // Un secret n'est jamais lu : décidé AVANT de toucher à la valeur (qui reste dans le cache d'UIA, jamais
        // copiée ; les applis ne l'exposent d'ailleurs pas pour un champ mot de passe).
        if !logique::est_secret(&p, logique::role_de(p.type_controle)) {
            p.valeur = Var::cache(el, ua::UIA_ValueValuePropertyId)
                .and_then(|v| v.texte())
                .map(|v| logique::borner(&v, logique::VALEUR_MAX));
        }
    }
    p
}

/// Les éléments d'un tableau UIA (au plus `max`).
fn elements_de(tab: &IUIAutomationElementArray, max: usize) -> Vec<IUIAutomationElement> {
    // SAFETY: tableau COM local ; les indices restent dans sa longueur.
    unsafe {
        let n = usize::try_from(tab.Length().unwrap_or(0)).unwrap_or(0).min(max);
        (0..n).filter_map(|i| tab.GetElement(i as i32).ok()).collect()
    }
}

/// Les enfants mis en cache par un `BuildUpdatedCache` de portée « enfants ».
fn enfants_en_cache(el: &IUIAutomationElement) -> Vec<IUIAutomationElement> {
    // SAFETY: lecture du cache local ; « aucun enfant » rend un pointeur nul (erreur vide) : liste vide.
    match unsafe { el.GetCachedChildren() } {
        Ok(tab) => elements_de(&tab, usize::MAX),
        Err(_) => vec![],
    }
}

/// Une requête de cache sur la vue « contrôle ».
fn requete_cache(
    uia: &IUIAutomation,
    filtre: &IUIAutomationCondition,
    portee: TreeScope,
    proprietes: &[UIA_PROPERTY_ID],
) -> Result<IUIAutomationCacheRequest, String> {
    // SAFETY: appels COM locaux (construction d'une requête) sur le fil UIA.
    unsafe {
        let r = uia.CreateCacheRequest().map_err(|e| format!("requête de cache : {}", texte_erreur(&e)))?;
        for p in proprietes {
            r.AddProperty(*p).map_err(|e| format!("propriété {} : {}", p.0, texte_erreur(&e)))?;
        }
        r.SetTreeScope(portee).map_err(|e| format!("portée du cache : {}", texte_erreur(&e)))?;
        r.SetTreeFilter(filtre).map_err(|e| format!("filtre du cache : {}", texte_erreur(&e)))?;
        Ok(r)
    }
}

fn code(e: &windows::core::Error) -> u32 {
    e.code().0 as u32
}

fn texte_erreur(e: &windows::core::Error) -> String {
    logique::texte_code(code(e), &e.message())
}

/// L'élément n'existe plus (ou l'appel n'a rien rendu).
fn disparu(e: &windows::core::Error) -> bool {
    e.code().is_ok() || logique::non_disponible(code(e))
}

/// Un motif de l'élément, ou « rien n'est parti » s'il ne le prend pas en charge.
fn motif<T: Interface>(el: &IUIAutomationElement, id: UIA_PATTERN_ID, nom: &str) -> Result<T, ErreurUia> {
    // SAFETY: appel COM sur le fil UIA ; un motif absent rend un pointeur nul (erreur vide).
    match unsafe { el.GetCurrentPatternAs::<T>(id) } {
        Ok(m) => Ok(m),
        Err(e) if e.code().is_ok() => Err(ErreurUia::RienParti(format!(
            "motif {nom} absent : l'élément ne le prend pas en charge, rien n'est parti"
        ))),
        Err(e) => Err(ErreurUia::RienParti(format!("motif {nom} illisible ({}) : rien n'est parti", texte_erreur(&e)))),
    }
}

// ---------------------------------------------------------------------------------------------------------------
// Appels d'action bornés (fil d'appel jetable)

/// Un objet COM passé du fil UIA à un fil d'appel.
struct Envoi<T>(T);

// SAFETY: le fil UIA et les fils d'appel sont tous initialisés COINIT_MULTITHREADED : un pointeur d'interface obtenu
// dans le MTA s'y utilise depuis n'importe quel fil (règle des appartements COM), et les objets client d'UI
// Automation sont libres de fil. L'objet n'est utilisé que par le fil qui le reçoit.
unsafe impl<T> Send for Envoi<T> {}

impl<T> Envoi<T> {
    /// Le prendre (par une méthode : une fermeture `move` capture alors l'`Envoi` entier, qui est `Send`).
    fn prendre(self) -> T {
        self.0
    }
}

static APPELS_EN_VOL: AtomicUsize = AtomicUsize::new(0);

/// Décompte un fil d'appel à sa fin, même s'il panique.
struct FinAppel;

impl Drop for FinAppel {
    fn drop(&mut self) {
        APPELS_EN_VOL.fetch_sub(1, Ordering::SeqCst);
    }
}

enum Issue<T> {
    Fait(T),
    Echec { code: u32, message: String },
    Expire,
}

/// Lance `f` sur un fil d'appel du MTA et l'attend au plus `delai`. `Err` : rien n'a été lancé.
fn appel_borne<T, F>(delai: Duration, f: F) -> Result<Issue<T>, String>
where
    T: Send + 'static,
    F: FnOnce() -> windows::core::Result<T> + Send + 'static,
{
    if APPELS_EN_VOL.load(Ordering::SeqCst) >= APPELS_EN_VOL_MAX {
        return Err(format!(
            "{APPELS_EN_VOL_MAX} appels encore bloqués dans des applis qui ne répondent pas : rien n'est parti \
             (attends qu'elles se débloquent, ou ferme l'appli figée)"
        ));
    }
    let (tx, rx) = mpsc::channel();
    APPELS_EN_VOL.fetch_add(1, Ordering::SeqCst);
    let lance = std::thread::Builder::new().name("uia-appel".into()).spawn(move || {
        let _fin = FinAppel;
        // SAFETY: initialise COM (MTA) pour ce fil ; équilibré par CoUninitialize ci-dessous si réussi.
        let init = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        let r = f().map_err(|e| (code(&e), e.message()));
        let _ = tx.send(r);
        if init.is_ok() {
            // SAFETY: `f` et ses objets COM sont détruits ; plus rien de COM ne vit sur ce fil.
            unsafe { CoUninitialize() };
        }
    });
    if let Err(e) = lance {
        APPELS_EN_VOL.fetch_sub(1, Ordering::SeqCst);
        return Err(format!("fil d'appel non lancé ({e}) : rien n'est parti"));
    }
    Ok(match rx.recv_timeout(delai) {
        Ok(Ok(v)) => Issue::Fait(v),
        Ok(Err((code, message))) => Issue::Echec { code, message },
        Err(mpsc::RecvTimeoutError::Timeout) => Issue::Expire,
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Issue::Echec { code: logique::E_FAIL, message: "le fil d'appel s'est interrompu".into() }
        }
    })
}

/// Un appel d'action, traduit en « fait », « rien n'est parti » ou « peut-être parti ».
fn appel<T, F>(quoi: &str, delai: Duration, f: F) -> Result<T, ErreurUia>
where
    T: Send + 'static,
    F: FnOnce() -> windows::core::Result<T> + Send + 'static,
{
    match appel_borne(delai, f) {
        Err(m) => Err(ErreurUia::RienParti(format!("{quoi} : {m}"))),
        Ok(Issue::Fait(v)) => Ok(v),
        Ok(Issue::Echec { code, message }) if logique::refus_net(code) => Err(ErreurUia::RienParti(format!(
            "{quoi} refusé par l'appli — {} : rien n'est parti",
            logique::texte_code(code, &message)
        ))),
        Ok(Issue::Echec { code, message }) => Err(ErreurUia::PeutEtre(format!(
            "{quoi} parti puis en échec — {} : relis l'écran, ne rejoue pas",
            logique::texte_code(code, &message)
        ))),
        Ok(Issue::Expire) => Err(ErreurUia::PeutEtre(format!(
            "{quoi} parti, sans réponse en {} s (appli occupée, ou boîte de dialogue modale ouverte ?) : relis \
             l'écran, ne rejoue pas",
            delai.as_secs()
        ))),
    }
}

/// Une méthode d'un motif sans argument (`Invoke`, `Toggle`…), appelée sur un fil d'appel.
fn envoyer<P, T>(quoi: &str, p: &P, f: unsafe fn(&P) -> windows::core::Result<T>) -> Result<T, ErreurUia>
where
    P: Interface + Clone + 'static,
    T: Send + 'static,
{
    let e = Envoi(p.clone());
    appel(quoi, DELAI_ACTION, move || {
        let p = e.prendre();
        // SAFETY: `f` est une méthode COM du motif, obtenu sur le fil UIA et appelé depuis un fil du même MTA
        // (voir `Envoi`).
        unsafe { f(&p) }
    })
}

// ---------------------------------------------------------------------------------------------------------------
// Le fil UIA

/// Ce que le fil garde d'une fenêtre lue.
struct Table {
    elements: HashMap<String, (IUIAutomationElement, u16)>,
    lu: Instant,
    tronque: bool,
}

struct Lecteur {
    uia: IUIAutomation,
    uia2: Option<IUIAutomation2>,
    /// La vue « contrôle » (parents pour `contient` et `Defiler`).
    vue: IUIAutomationTreeWalker,
    /// Sa condition (enfants mis en cache, recherche des options).
    filtre: IUIAutomationCondition,
    /// Portée « élément », vue brute : toutes les propriétés.
    cache_noeud: IUIAutomationCacheRequest,
    /// Portée « élément + enfants », vue « contrôle » : toutes les propriétés.
    cache_enfants: IUIAutomationCacheRequest,
    /// Portée « élément », vue brute : RuntimeId seulement.
    cache_rid: IUIAutomationCacheRequest,
    tables: HashMap<Hwnd, Table>,
    /// Éléments vus au point ou au focus, hors de toute lecture d'arbre : clé → (élément, fenêtre, profondeur).
    hors_arbre: HashMap<String, (IUIAutomationElement, Hwnd, u16)>,
    /// Délai de transaction réglé en dernier (ms).
    delai_courant: u32,
}

/// Le corps du fil UIA.
fn principal(rx: mpsc::Receiver<Demande>, init: mpsc::Sender<Result<(), String>>) {
    // SAFETY: initialise COM (MTA) pour ce fil ; équilibré par CoUninitialize en fin de fil.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_err() {
        let _ = init.send(Err(format!("COM non initialisé : {}", logique::texte_code(hr.0 as u32, &hr.message()))));
        return;
    }
    match Lecteur::nouveau() {
        Ok(mut l) => {
            let _ = init.send(Ok(()));
            l.boucle(&rx);
        }
        Err(m) => {
            let _ = init.send(Err(m));
        }
    }
    // SAFETY: le lecteur (et tous ses objets COM) est détruit à la fin du `match` : plus rien de COM ne vit ici.
    unsafe { CoUninitialize() };
}

fn repondre<T>(rep: Rep<T>, f: impl FnOnce() -> T) {
    // Le demandeur a abandonné : on ne fait rien (surtout pas une action dont personne n'attend l'issue).
    if !rep.is_closed() {
        let _ = rep.send(f());
    }
}

impl Lecteur {
    fn nouveau() -> Result<Lecteur, String> {
        // SAFETY: COM est initialisé (MTA) sur ce fil par `principal` ; les objets créés ici restent sur ce fil (ou
        // passent à un fil d'appel du même MTA, voir `Envoi`).
        let (uia, uia2, vue, filtre, brut) = unsafe {
            let uia: IUIAutomation = match CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) {
                Ok(u) => u,
                Err(_) => CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| format!("UI Automation indisponible : {}", texte_erreur(&e)))?,
            };
            let uia2 = uia.cast::<IUIAutomation2>().ok();
            if let Some(u) = &uia2 {
                let _ = u.SetConnectionTimeout(DELAI_CONNEXION_MS);
                let _ = u.SetTransactionTimeout(DELAI_LECTURE_MS);
            }
            let vue = uia.ControlViewWalker().map_err(|e| format!("vue contrôle : {}", texte_erreur(&e)))?;
            let filtre = uia.ControlViewCondition().map_err(|e| format!("vue contrôle : {}", texte_erreur(&e)))?;
            let brut = uia.RawViewCondition().map_err(|e| format!("vue brute : {}", texte_erreur(&e)))?;
            (uia, uia2, vue, filtre, brut)
        };
        let element_et_enfants = TreeScope(TreeScope_Element.0 | TreeScope_Children.0);
        Ok(Lecteur {
            // Un élément seul (au point, focus, relecture) peut n'exister que dans la vue brute (le texte d'un
            // bouton) : son cache ne doit pas être filtré par la vue « contrôle ».
            cache_noeud: requete_cache(&uia, &brut, TreeScope_Element, &PROPRIETES)?,
            // Les enfants, eux, sont ceux de la vue « contrôle » (ni la décoration ni les nœuds vides de la vue brute).
            cache_enfants: requete_cache(&uia, &filtre, element_et_enfants, &PROPRIETES)?,
            cache_rid: requete_cache(&uia, &brut, TreeScope_Element, &[ua::UIA_RuntimeIdPropertyId])?,
            uia,
            uia2,
            vue,
            filtre,
            tables: HashMap::new(),
            hors_arbre: HashMap::new(),
            delai_courant: DELAI_LECTURE_MS,
        })
    }

    fn boucle(&mut self, rx: &mpsc::Receiver<Demande>) {
        while let Ok(d) = rx.recv() {
            if matches!(d, Demande::Arret) {
                break;
            }
            let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.traiter(d)));
            if r.is_err() {
                eprintln!("uia : une demande a échoué (panique) ; le fil de lecture continue");
            }
        }
    }

    fn traiter(&mut self, d: Demande) {
        match d {
            Demande::Arbre { hwnd, max, echeance_ms, rep } => repondre(rep, || self.arbre(hwnd, max, echeance_ms)),
            Demande::Relire { cle, rep } => repondre(rep, || self.relire(&cle)),
            Demande::AuPoint { x, y, rep } => repondre(rep, || self.au_point(x, y)),
            Demande::Contient { ancetre, cle, rep } => repondre(rep, || self.contient(&ancetre, &cle)),
            Demande::Agir { cle, action, rep } => repondre(rep, || self.agir(&cle, action)),
            Demande::Texte { cle, max, rep } => repondre(rep, || self.texte(&cle, max)),
            Demande::LongueurSecret { cle, rep } => repondre(rep, || self.longueur_secret(&cle)),
            Demande::PositionCurseur { cle, rep } => repondre(rep, || self.position_curseur(&cle)),
            Demande::Focus { rep } => repondre(rep, || self.focus()),
            Demande::Arret => {}
        }
    }

    // --- délais -------------------------------------------------------------------------------------------------

    /// Règle le délai de transaction d'UIA (arrondi à 100 ms pour ne pas le changer à chaque nœud).
    fn regler_delai(&mut self, ms: u32) {
        let ms = ms.clamp(DELAI_MIN_MS, DELAI_MAX_MS) / 100 * 100;
        if ms == self.delai_courant {
            return;
        }
        if let Some(u) = &self.uia2 {
            // SAFETY: réglage local de l'objet UIA (aucun appel vers une appli).
            let _ = unsafe { u.SetTransactionTimeout(ms) };
        }
        self.delai_courant = ms;
    }

    /// Le délai de transaction = ce qui reste avant `fin`.
    fn delai_jusqua(&mut self, fin: Instant) {
        let reste = fin.saturating_duration_since(Instant::now()).as_millis();
        self.regler_delai(u32::try_from(reste).unwrap_or(u32::MAX));
    }

    // --- tables -------------------------------------------------------------------------------------------------

    fn purger(&mut self) {
        self.tables.retain(|h, _| fenetre_existe(*h));
        self.hors_arbre.retain(|_, (_, h, _)| fenetre_existe(*h));
    }

    fn trouver(&self, cle: &str, hwnd: Hwnd) -> Option<(IUIAutomationElement, Hwnd, u16)> {
        if let Some((e, p)) = self.tables.get(&hwnd).and_then(|t| t.elements.get(cle)) {
            return Some((e.clone(), hwnd, *p));
        }
        self.hors_arbre.get(cle).map(|(e, h, p)| (e.clone(), *h, *p))
    }

    fn oublier(&mut self, cle: &str) {
        for t in self.tables.values_mut() {
            t.elements.remove(cle);
        }
        self.hors_arbre.remove(cle);
    }

    /// Garde un élément vu hors d'un arbre (au point, focus), s'il n'est pas déjà connu.
    fn retenir(&mut self, cle: &str, el: &IUIAutomationElement, hwnd: Hwnd, prof: u16) {
        if self.trouver(cle, hwnd).is_some() {
            return;
        }
        if self.hors_arbre.len() >= HORS_ARBRE_MAX {
            self.hors_arbre.clear();
        }
        self.hors_arbre.insert(cle.to_string(), (el.clone(), hwnd, prof));
    }

    /// L'élément d'une clé : la table de la dernière lecture, sinon une relecture de sa fenêtre.
    fn element(&mut self, cle: &str) -> Result<Option<(IUIAutomationElement, Hwnd, u16)>, String> {
        let (hwnd, _) = logique::analyser_cle(cle)
            .ok_or_else(|| "référence illisible : relis l'écran (`ecran regard`)".to_string())?;
        if let Some(t) = self.trouver(cle, hwnd) {
            return Ok(Some(t));
        }
        if !fenetre_existe(hwnd) || cle.contains(":@") {
            return Ok(None);
        }
        // Lue il y a un instant, entière, et sans cette clé : l'élément n'existe plus.
        if self.tables.get(&hwnd).is_some_and(|t| !t.tronque && t.lu.elapsed() < TABLE_FRAICHE) {
            return Ok(None);
        }
        let fin = Instant::now() + Duration::from_millis(RECHERCHE_ECHEANCE_MS);
        self.lire_arbre(hwnd, RECHERCHE_MAX_NOEUDS, fin)?;
        Ok(self.trouver(cle, hwnd))
    }

    // --- lecture d'une fenêtre ----------------------------------------------------------------------------------

    fn arbre(&mut self, hwnd: Hwnd, max: usize, echeance_ms: u64) -> Result<(Vec<Noeud>, bool), String> {
        self.purger();
        let fin = Instant::now() + Duration::from_millis(echeance_ms.max(100));
        if !fenetre_existe(hwnd) {
            return Err(format!("fenêtre 0x{hwnd:x} fermée : relis la liste (`ecran fenetres`)"));
        }
        let mut r = self.lire_arbre(hwnd, max, fin)?;
        if r.0.len() < 5
            && classe_fenetre(hwnd_de(hwnd)).starts_with("Chrome_WidgetWin")
            && Instant::now() + Duration::from_millis(400) < fin
        {
            // Chromium, Edge, Electron n'exposent leur arbre qu'après une première demande : on relit une fois.
            std::thread::sleep(Duration::from_millis(300));
            r = self.lire_arbre(hwnd, max, fin)?;
        }
        Ok(r)
    }

    /// Parcours en profondeur (ordre du document), un aller-retour par nœud, borné en nombre et en temps.
    fn lire_arbre(&mut self, hwnd: Hwnd, max: usize, fin: Instant) -> Result<(Vec<Noeud>, bool), String> {
        self.delai_jusqua(fin);
        // SAFETY: appel COM sur le fil UIA ; une poignée périmée rend une erreur, pas un comportement indéfini.
        let racine = unsafe { self.uia.ElementFromHandleBuildCache(hwnd_de(hwnd), &self.cache_noeud) }
            .map_err(|e| format!("fenêtre 0x{hwnd:x} illisible par UI Automation : {}", texte_erreur(&e)))?;
        let mut noeuds: Vec<Noeud> = Vec::new();
        let mut table: HashMap<String, (IUIAutomationElement, u16)> = HashMap::new();
        let mut tronque = false;
        let mut pile: Vec<(IUIAutomationElement, u16, String)> = vec![(racine, 0, "0".into())];
        while let Some((el, prof, chemin)) = pile.pop() {
            if noeuds.len() >= max || Instant::now() >= fin {
                tronque = true;
                break;
            }
            let p = lire_proprietes(&el);
            let mut cle = if p.runtime_id.is_empty() {
                logique::cle_par_chemin(hwnd, &chemin)
            } else {
                logique::cle_de(hwnd, &p.runtime_id)
            };
            if table.contains_key(&cle) {
                // Deux nœuds au même RuntimeId (appli fautive) : le second garde une clé à lui.
                cle = format!("{cle}~{chemin}");
            }
            let feuille = logique::enfants_inutiles(p.type_controle) || prof >= PROFONDEUR_MAX;
            noeuds.push(logique::noeud_de(p, hwnd, prof, cle.clone()));
            if !feuille {
                self.delai_jusqua(fin);
                // SAFETY: appel COM sur le fil UIA : un aller-retour rend les enfants (vue « contrôle ») et toutes leurs
                // propriétés.
                match unsafe { el.BuildUpdatedCache(&self.cache_enfants) } {
                    Ok(maj) => {
                        let enfants = enfants_en_cache(&maj);
                        // Plus d'enfants que de place : ceux d'au-delà ne seraient jamais atteints.
                        let place = max.saturating_sub(noeuds.len());
                        if enfants.len() > place {
                            tronque = true;
                        }
                        for (i, c) in enfants.into_iter().enumerate().take(place).rev() {
                            pile.push((c, prof.saturating_add(1), format!("{chemin}.{i}")));
                        }
                    }
                    Err(e) if code(&e) == logique::UIA_E_TIMEOUT => tronque = true,
                    // Disparu entre-temps : ses enfants avec lui.
                    Err(_) => {}
                }
            }
            table.insert(cle, (el, prof));
        }
        if !pile.is_empty() {
            tronque = true;
        }
        self.tables.insert(hwnd, Table { elements: table, lu: Instant::now(), tronque });
        while self.tables.len() > TABLES_MAX {
            let Some(vieille) = self.tables.iter().min_by_key(|(_, t)| t.lu).map(|(h, _)| *h) else { break };
            self.tables.remove(&vieille);
        }
        Ok((noeuds, tronque))
    }

    // --- un élément ---------------------------------------------------------------------------------------------

    fn relire(&mut self, cle: &str) -> Result<Option<Noeud>, String> {
        let Some((el, hwnd, prof)) = self.element(cle)? else { return Ok(None) };
        self.regler_delai(DELAI_LECTURE_MS);
        // SAFETY: appel COM sur le fil UIA : relit l'élément chez l'appli (valeurs de l'instant).
        match unsafe { el.BuildUpdatedCache(&self.cache_noeud) } {
            Ok(maj) => {
                let p = lire_proprietes(&maj);
                let rid = logique::analyser_cle(cle).map(|(_, r)| r).unwrap_or_default();
                if !rid.is_empty() && !p.runtime_id.is_empty() && p.runtime_id != rid {
                    self.oublier(cle);
                    return Ok(None);
                }
                Ok(Some(logique::noeud_de(p, hwnd, prof, cle.to_string())))
            }
            Err(e) if disparu(&e) => {
                self.oublier(cle);
                Ok(None)
            }
            Err(e) => Err(format!("élément illisible : {}", texte_erreur(&e))),
        }
    }

    fn au_point(&mut self, x: i32, y: i32) -> Result<Option<Noeud>, String> {
        let pt = POINT { x, y };
        // SAFETY: lectures Win32 sans effet de bord (les fenêtres transparentes du cadre ne sont pas touchées).
        let racine = unsafe { GetAncestor(WindowFromPoint(pt), GA_ROOT) };
        if racine.is_invalid() {
            return Ok(None);
        }
        self.regler_delai(DELAI_LECTURE_MS);
        // SAFETY: appel COM sur le fil UIA.
        let el = match unsafe { self.uia.ElementFromPointBuildCache(pt, &self.cache_noeud) } {
            Ok(e) => e,
            Err(e) if disparu(&e) => return Ok(None),
            Err(e) => return Err(format!("au point {x},{y} : {}", texte_erreur(&e))),
        };
        let p = lire_proprietes(&el);
        let h = racine.0 as Hwnd;
        let cle = if p.runtime_id.is_empty() {
            logique::cle_hors_arbre(h, &format!("{x},{y}"))
        } else {
            logique::cle_de(h, &p.runtime_id)
        };
        let prof = self.trouver(&cle, h).map(|t| t.2).unwrap_or(0);
        self.retenir(&cle, &el, h, prof);
        Ok(Some(logique::noeud_de(p, h, prof, cle)))
    }

    fn focus(&mut self) -> Result<Option<Noeud>, String> {
        self.regler_delai(DELAI_LECTURE_MS);
        // SAFETY: appel COM sur le fil UIA.
        let el = match unsafe { self.uia.GetFocusedElementBuildCache(&self.cache_noeud) } {
            Ok(e) => e,
            Err(e) if disparu(&e) => return Ok(None),
            Err(e) => return Err(format!("focus illisible : {}", texte_erreur(&e))),
        };
        let p = lire_proprietes(&el);
        // SAFETY: lectures Win32 sans effet de bord.
        let racine = unsafe {
            let h = if p.hwnd_natif != 0 { GetAncestor(hwnd_de(p.hwnd_natif), GA_ROOT) } else { HWND::default() };
            if h.is_invalid() {
                GetAncestor(GetForegroundWindow(), GA_ROOT)
            } else {
                h
            }
        };
        let h = racine.0 as Hwnd;
        let cle = if p.runtime_id.is_empty() {
            logique::cle_hors_arbre(h, "focus")
        } else {
            logique::cle_de(h, &p.runtime_id)
        };
        let prof = self.trouver(&cle, h).map(|t| t.2).unwrap_or(0);
        self.retenir(&cle, &el, h, prof);
        Ok(Some(logique::noeud_de(p, h, prof, cle)))
    }

    fn contient(&mut self, ancetre: &str, cle: &str) -> Result<bool, String> {
        if ancetre == cle {
            return Ok(true);
        }
        let (_, rid_a) = logique::analyser_cle(ancetre)
            .ok_or_else(|| "référence illisible : relis l'écran (`ecran regard`)".to_string())?;
        let Some((el, ..)) = self.element(cle)? else { return Ok(false) };
        // Sans RuntimeId, on compare les éléments eux-mêmes.
        let el_a = if rid_a.is_empty() {
            match self.element(ancetre)? {
                Some((a, ..)) => Some(a),
                None => return Ok(false),
            }
        } else {
            None
        };
        let fin = Instant::now() + Duration::from_millis(u64::from(DELAI_LECTURE_MS));
        let mut courant = el;
        for _ in 0..PROFONDEUR_MAX {
            let pareil = match &el_a {
                // SAFETY: appel COM sur le fil UIA (comparaison des identifiants d'exécution).
                Some(a) => unsafe { self.uia.CompareElements(&courant, a) }.map(|b| b.as_bool()).unwrap_or(false),
                None => runtime_id(&courant) == rid_a,
            };
            if pareil {
                return Ok(true);
            }
            if Instant::now() >= fin {
                return Err("hit-test : délai dépassé en remontant les parents".into());
            }
            self.delai_jusqua(fin);
            // SAFETY: appel COM sur le fil UIA ; le parent revient avec son RuntimeId en cache.
            match unsafe { self.vue.GetParentElementBuildCache(&courant, &self.cache_rid) } {
                Ok(p) => courant = p,
                Err(_) => break,
            }
        }
        Ok(false)
    }

    fn position_curseur(&mut self, cle: &str) -> Result<Option<(i64, i64, i64)>, String> {
        let Some((el, _, _)) = self.element(cle)? else {
            return Err("l'élément a disparu : relis l'écran (`ecran regard`)".into());
        };
        self.regler_delai(DELAI_LECTURE_MS);
        // SAFETY: appel COM sur le fil UIA (valeurs de l'instant).
        let maj = unsafe { el.BuildUpdatedCache(&self.cache_noeud) }.map_err(|e| format!("élément illisible : {}", texte_erreur(&e)))?;
        let natif = lire_proprietes(&maj).hwnd_natif;
        if natif == 0 || !classe_fenetre(hwnd_de(natif)).to_ascii_lowercase().contains("trackbar32") {
            return Ok(None);
        }
        const WM_USER: u32 = 0x0400;
        let lire = |msg: u32| -> Option<i64> {
            let mut r: usize = 0;
            // SAFETY: `natif` est la fenêtre native d'un curseur Win32 ; TBM_GETPOS/GETRANGEMIN/GETRANGEMAX ne prennent
            // ni ne rendent de pointeur ; `r` est local ; SMTO_ABORTIFHUNG borne l'attente à 1 s.
            let ok = unsafe {
                windows::Win32::UI::WindowsAndMessaging::SendMessageTimeoutW(
                    HWND(natif as *mut core::ffi::c_void),
                    msg,
                    windows::Win32::Foundation::WPARAM(0),
                    LPARAM(0),
                    windows::Win32::UI::WindowsAndMessaging::SMTO_ABORTIFHUNG,
                    1000,
                    Some(&mut r),
                )
            };
            (ok.0 != 0).then_some(r as i32 as i64)
        };
        match (lire(WM_USER + 1), lire(WM_USER + 2), lire(WM_USER)) {
            (Some(min), Some(max), Some(pos)) => Ok(Some((min, max, pos))),
            _ => Ok(None),
        }
    }

    fn longueur_secret(&mut self, cle: &str) -> Result<Option<usize>, String> {
        let Some((el, _, _)) = self.element(cle)? else {
            return Err("l'élément a disparu : relis l'écran (`ecran regard`)".into());
        };
        self.regler_delai(DELAI_LECTURE_MS);
        // SAFETY: appel COM sur le fil UIA (valeurs de l'instant).
        let maj = unsafe { el.BuildUpdatedCache(&self.cache_noeud) }.map_err(|e| format!("élément illisible : {}", texte_erreur(&e)))?;
        let natif = lire_proprietes(&maj).hwnd_natif;
        if natif == 0 {
            return Ok(None);
        }
        let mut longueur: usize = 0;
        // SAFETY: `natif` vient d'UIA (fenêtre native du champ) ; WM_GETTEXTLENGTH ne prend ni ne rend de pointeur ;
        // `longueur` est une variable locale valide pendant l'appel ; SMTO_ABORTIFHUNG borne l'attente à 1 s.
        let r = unsafe {
            windows::Win32::UI::WindowsAndMessaging::SendMessageTimeoutW(
                HWND(natif as *mut core::ffi::c_void),
                windows::Win32::UI::WindowsAndMessaging::WM_GETTEXTLENGTH,
                windows::Win32::Foundation::WPARAM(0),
                LPARAM(0),
                windows::Win32::UI::WindowsAndMessaging::SMTO_ABORTIFHUNG,
                1000,
                Some(&mut longueur),
            )
        };
        Ok((r.0 != 0).then_some(longueur))
    }

    fn texte(&mut self, cle: &str, max: usize) -> Result<String, String> {
        let Some((el, hwnd, _)) = self.element(cle)? else {
            return Err("l'élément a disparu : relis l'écran (`ecran regard`)".into());
        };
        // Une seule échéance pour toute la lecture (une appli figée ne tient pas le fil plus longtemps).
        let fin = Instant::now() + Duration::from_millis(u64::from(DELAI_TEXTE_MS));
        let expire = || "texte : l'appli n'a pas tout rendu à temps (elle est occupée ?) : réessaie".to_string();
        self.delai_jusqua(fin);
        // SAFETY: appel COM sur le fil UIA (valeurs de l'instant).
        let maj = match unsafe { el.BuildUpdatedCache(&self.cache_noeud) } {
            Ok(m) => m,
            Err(e) if disparu(&e) => return Err("l'élément a disparu : relis l'écran (`ecran regard`)".into()),
            Err(e) => return Err(format!("élément illisible : {}", texte_erreur(&e))),
        };
        let p = lire_proprietes(&maj);
        if logique::est_secret(&p, logique::role_de(p.type_controle)) {
            return Err("secret : jamais lu".into());
        }
        let max = max.clamp(1, TEXTE_MAX);
        if p.a_motif("text") {
            let h = hwnd_de(hwnd);
            let terminal = logique::est_terminal(&classe_fenetre(h), &p.classe, &nom_processus(pid_fenetre(h)));
            self.delai_jusqua(fin);
            if let Some(t) = texte_par_motif(&maj, max, terminal) {
                return Ok(t);
            }
        }
        if Instant::now() >= fin {
            return Err(expire());
        }
        self.delai_jusqua(fin);
        if p.a_motif("value") {
            // SAFETY: appels COM sur le fil UIA ; le BSTR est libéré par son Drop.
            let v = unsafe {
                maj.GetCurrentPatternAs::<IUIAutomationValuePattern>(ua::UIA_ValuePatternId)
                    .and_then(|m| m.CurrentValue())
                    .map(|b| b.to_string())
            };
            if let Ok(v) = v {
                if !v.trim().is_empty() {
                    return Ok(logique::debut_de_texte(&v, max));
                }
            }
        }
        if Instant::now() >= fin {
            return Err(expire());
        }
        self.delai_jusqua(fin);
        // SAFETY: appel COM sur le fil UIA.
        let aide = unsafe { maj.CurrentHelpText() }.map(|b| b.to_string()).unwrap_or_default();
        let mut t = p.nom.trim().to_string();
        let aide = aide.trim();
        if !aide.is_empty() && aide != t {
            if !t.is_empty() {
                t.push('\n');
            }
            t.push_str(aide);
        }
        Ok(logique::debut_de_texte(&t, max))
    }

    // --- actions ------------------------------------------------------------------------------------------------

    fn agir(&mut self, cle: &str, action: ActionUia) -> Result<String, ErreurUia> {
        let disparu_msg =
            || ErreurUia::RienParti("l'élément a disparu : relis l'écran (`ecran regard`), rien n'est parti".into());
        let Some((el, _, _)) = self.element(cle).map_err(ErreurUia::RienParti)? else { return Err(disparu_msg()) };
        self.regler_delai(DELAI_LECTURE_MS);
        // SAFETY: appel COM sur le fil UIA : l'état de l'élément à l'instant, avant d'agir.
        let maj = match unsafe { el.BuildUpdatedCache(&self.cache_noeud) } {
            Ok(m) => m,
            Err(e) if disparu(&e) => {
                self.oublier(cle);
                return Err(disparu_msg());
            }
            Err(e) => {
                return Err(ErreurUia::RienParti(format!(
                    "élément illisible ({}) : rien n'est parti",
                    texte_erreur(&e)
                )))
            }
        };
        let p = lire_proprietes(&maj);
        let quoi = logique::resume(logique::role_de(p.type_controle), &p.nom);
        let besoin_actif = !matches!(action, ActionUia::MontrerDansVue | ActionUia::Defiler { .. });
        if besoin_actif && !p.actif {
            return Err(ErreurUia::RienParti(format!("{quoi} est désactivé : rien n'est parti")));
        }
        match action {
            ActionUia::Invoquer => {
                let m: IUIAutomationInvokePattern = motif(&maj, ua::UIA_InvokePatternId, "Invoke")?;
                envoyer("Invoke", &m, IUIAutomationInvokePattern::Invoke)?;
                Ok("Invoke".into())
            }
            ActionUia::Basculer => {
                let m: IUIAutomationTogglePattern = motif(&maj, ua::UIA_TogglePatternId, "Toggle")?;
                envoyer("Toggle", &m, IUIAutomationTogglePattern::Toggle)?;
                self.regler_delai(DELAI_LECTURE_MS);
                // SAFETY: appel COM sur le fil UIA.
                let apres = unsafe { m.CurrentToggleState() }.ok().map(|t| t.0);
                Ok(format!("Toggle → {}", logique::etat_bascule(apres)))
            }
            ActionUia::Valeur(v) => {
                let m: IUIAutomationValuePattern = motif(&maj, ua::UIA_ValuePatternId, "Value")?;
                // SAFETY: appel COM sur le fil UIA.
                if unsafe { m.CurrentIsReadOnly() }.map(|b| b.as_bool()).unwrap_or(false) {
                    return Err(ErreurUia::RienParti(format!("{quoi} est en lecture seule : rien n'est parti")));
                }
                // La valeur ne paraît jamais dans un message (un secret peut passer par ici) : sa longueur seulement.
                let n = v.chars().count();
                let e = Envoi(m);
                appel("SetValue", DELAI_ACTION, move || {
                    let m = e.prendre();
                    let b = BSTR::from(v.as_str());
                    // SAFETY: motif obtenu sur le fil UIA, appelé depuis un fil du même MTA (voir `Envoi`).
                    unsafe { m.SetValue(&b) }
                })?;
                Ok(format!("SetValue ({n} caractère{})", if n > 1 { "s" } else { "" }))
            }
            ActionUia::Selectionner => {
                let m: IUIAutomationSelectionItemPattern =
                    motif(&maj, ua::UIA_SelectionItemPatternId, "SelectionItem")?;
                envoyer("Select", &m, IUIAutomationSelectionItemPattern::Select)?;
                self.regler_delai(DELAI_LECTURE_MS);
                // SAFETY: appel COM sur le fil UIA.
                let lu = unsafe { m.CurrentIsSelected() }.ok().map(|b| b.as_bool());
                Ok(match lu {
                    Some(true) => "Select → sélectionné".into(),
                    Some(false) => "Select → toujours non sélectionné".into(),
                    None => "Select (état non relu)".into(),
                })
            }
            ActionUia::Deplier | ActionUia::Replier => {
                let deplier = action == ActionUia::Deplier;
                let m: IUIAutomationExpandCollapsePattern =
                    motif(&maj, ua::UIA_ExpandCollapsePatternId, "ExpandCollapse")?;
                // SAFETY: appel COM sur le fil UIA.
                let avant = unsafe { m.CurrentExpandCollapseState() }.ok().map(|s| s.0);
                match (deplier, avant) {
                    (_, Some(logique::DEPLIE_FEUILLE)) => {
                        return Err(ErreurUia::RienParti(format!("{quoi} n'a rien à déplier : rien n'est parti")))
                    }
                    (true, Some(logique::DEPLIE_DEPLIE)) => return Ok("déjà déplié : rien envoyé".into()),
                    (false, Some(logique::DEPLIE_REPLIE)) => return Ok("déjà replié : rien envoyé".into()),
                    _ => {}
                }
                if deplier {
                    envoyer("Expand", &m, IUIAutomationExpandCollapsePattern::Expand)?;
                } else {
                    envoyer("Collapse", &m, IUIAutomationExpandCollapsePattern::Collapse)?;
                }
                self.regler_delai(DELAI_LECTURE_MS);
                // SAFETY: appel COM sur le fil UIA.
                let apres = unsafe { m.CurrentExpandCollapseState() }.ok().map(|s| s.0);
                Ok(format!("{} → {}", if deplier { "Expand" } else { "Collapse" }, logique::etat_deplie(apres)))
            }
            ActionUia::Regler(v) => {
                if !v.is_finite() {
                    return Err(ErreurUia::RienParti("valeur non numérique : rien n'est parti".into()));
                }
                let m: IUIAutomationRangeValuePattern = motif(&maj, ua::UIA_RangeValuePatternId, "RangeValue")?;
                // SAFETY: appels COM sur le fil UIA.
                let (seule, min, max) = unsafe {
                    (
                        m.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(false),
                        m.CurrentMinimum().ok(),
                        m.CurrentMaximum().ok(),
                    )
                };
                if seule {
                    return Err(ErreurUia::RienParti(format!("{quoi} est en lecture seule : rien n'est parti")));
                }
                if let (Some(a), Some(b)) = (min, max) {
                    if a <= b && (v < a || v > b) {
                        return Err(ErreurUia::RienParti(format!(
                            "{} hors de la plage [{} ; {}] de {quoi} : rien n'est parti",
                            logique::nombre(v),
                            logique::nombre(a),
                            logique::nombre(b)
                        )));
                    }
                }
                let e = Envoi(m.clone());
                appel("RangeValue.SetValue", DELAI_ACTION, move || {
                    let m = e.prendre();
                    // SAFETY: motif obtenu sur le fil UIA, appelé depuis un fil du même MTA (voir `Envoi`).
                    unsafe { m.SetValue(v) }
                })?;
                self.regler_delai(DELAI_LECTURE_MS);
                // SAFETY: appel COM sur le fil UIA.
                let lu = unsafe { m.CurrentValue() }.ok();
                Ok(format!("RangeValue.SetValue → {}", lu.map(logique::nombre).unwrap_or_else(|| "non relu".into())))
            }
            ActionUia::MontrerDansVue => {
                let m: IUIAutomationScrollItemPattern = motif(&maj, ua::UIA_ScrollItemPatternId, "ScrollItem")?;
                envoyer("ScrollIntoView", &m, IUIAutomationScrollItemPattern::ScrollIntoView)?;
                Ok("ScrollIntoView".into())
            }
            ActionUia::Focus => {
                envoyer("SetFocus", &maj, IUIAutomationElement::SetFocus)?;
                Ok("SetFocus".into())
            }
            ActionUia::ChoisirOption(libelle) => self.choisir_option(&maj, &libelle, &quoi),
            ActionUia::Defiler { horizontal, pas } => self.defiler(&maj, horizontal, pas),
            ActionUia::ActionParDefaut => {
                let m: IUIAutomationLegacyIAccessiblePattern =
                    motif(&maj, ua::UIA_LegacyIAccessiblePatternId, "LegacyIAccessible")?;
                envoyer("DoDefaultAction", &m, IUIAutomationLegacyIAccessiblePattern::DoDefaultAction)?;
                Ok("DoDefaultAction".into())
            }
        }
    }

    /// Liste déroulante (ou liste) : déplier, trouver l'option par libellé, la sélectionner, replier.
    fn choisir_option(&mut self, el: &IUIAutomationElement, libelle: &str, quoi: &str) -> Result<String, ErreurUia> {
        if libelle.trim().is_empty() {
            return Err(ErreurUia::RienParti("option vide : dis laquelle choisir, rien n'est parti".into()));
        }
        self.regler_delai(DELAI_LECTURE_MS);
        // SAFETY: appel COM sur le fil UIA.
        let ec: Option<IUIAutomationExpandCollapsePattern> =
            unsafe { el.GetCurrentPatternAs(ua::UIA_ExpandCollapsePatternId) }.ok();
        let mut deplie_ici = false;
        if let Some(m) = &ec {
            // SAFETY: appel COM sur le fil UIA.
            if unsafe { m.CurrentExpandCollapseState() }.ok() == Some(ExpandCollapseState_Collapsed) {
                envoyer("Expand", m, IUIAutomationExpandCollapsePattern::Expand)?;
                deplie_ici = true;
                // La liste se remplit à l'ouverture (WinUI, Chromium).
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        self.regler_delai(DELAI_LECTURE_MS);
        let options = self.options_de(el);
        let Some(i) = logique::meilleure_option(options.iter().map(|(_, n)| n.as_str()), libelle) else {
            if deplie_ici {
                replier_sans_bruit(&ec);
            }
            let vus: Vec<String> =
                options.iter().take(12).map(|(_, n)| format!("« {} »", logique::borner(n, 40))).collect();
            let lues = if vus.is_empty() {
                " (aucune option lue)".to_string()
            } else {
                format!(" ; options lues : {}{}", vus.join(", "), if options.len() > 12 { " …" } else { "" })
            };
            return Err(ErreurUia::RienParti(format!(
                "option « {} » absente de {quoi}{lues} : rien n'a été choisi",
                logique::borner(libelle, 60)
            )));
        };
        let (option, nom) = &options[i];
        let r = selectionner_option(option);
        // Replier ce qui est resté ouvert (la sélection le ferme souvent d'elle-même).
        if let Some(m) = &ec {
            self.regler_delai(DELAI_LECTURE_MS);
            // SAFETY: appel COM sur le fil UIA.
            let etat = unsafe { m.CurrentExpandCollapseState() }.ok().map(|s| s.0);
            if matches!(etat, Some(logique::DEPLIE_DEPLIE) | Some(logique::DEPLIE_PARTIEL)) {
                replier_sans_bruit(&ec);
            }
        }
        let fait = r?;
        let lu =
            valeur_affichee(el).map(|v| format!(", valeur lue : « {} »", logique::borner(&v, 60))).unwrap_or_default();
        Ok(format!("option « {} » choisie ({fait}){lu}", logique::borner(nom, 60)))
    }

    /// Les options (éléments de liste, de menu, d'arbre, lignes) sous un élément, avec leur nom.
    fn options_de(&self, el: &IUIAutomationElement) -> Vec<(IUIAutomationElement, String)> {
        // SAFETY: appel COM sur le fil UIA ; le tableau rendu est parcouru dans ses bornes.
        let Ok(tab) = (unsafe { el.FindAllBuildCache(TreeScope_Descendants, &self.filtre, &self.cache_noeud) }) else {
            return vec![];
        };
        elements_de(&tab, OPTIONS_MAX)
            .into_iter()
            .filter_map(|e| {
                let p = lire_proprietes(&e);
                let nom = p.nom.trim().to_string();
                (logique::est_option(p.type_controle) && !nom.is_empty()).then_some((e, nom))
            })
            .collect()
    }

    /// Défile l'élément ou son plus proche ancêtre défilable dans ce sens.
    fn defiler(&mut self, el: &IUIAutomationElement, horizontal: bool, pas: i32) -> Result<String, ErreurUia> {
        let sens = logique::sens_defilement(horizontal, pas);
        if pas == 0 {
            return Ok("0 cran : rien à défiler, rien envoyé".into());
        }
        self.regler_delai(DELAI_LECTURE_MS);
        let fin = Instant::now() + Duration::from_millis(u64::from(DELAI_LECTURE_MS));
        let mut courant = el.clone();
        let mut trouve: Option<IUIAutomationScrollPattern> = None;
        for _ in 0..PROFONDEUR_MAX {
            self.delai_jusqua(fin);
            // SAFETY: appels COM sur le fil UIA.
            let possible = unsafe {
                courant.GetCurrentPatternAs::<IUIAutomationScrollPattern>(ua::UIA_ScrollPatternId).ok().filter(|m| {
                    if horizontal { m.CurrentHorizontallyScrollable() } else { m.CurrentVerticallyScrollable() }
                        .map(|b| b.as_bool())
                        .unwrap_or(false)
                })
            };
            if possible.is_some() {
                trouve = possible;
                break;
            }
            if Instant::now() >= fin {
                break;
            }
            // SAFETY: appel COM sur le fil UIA.
            match unsafe { self.vue.GetParentElement(&courant) } {
                Ok(p) => courant = p,
                Err(_) => break,
            }
        }
        let Some(m) = trouve else {
            return Err(ErreurUia::RienParti(format!(
                "ni l'élément ni ses parents ne défilent {sens} par UI Automation : rien n'est parti (la molette, \
                 elle, peut marcher)"
            )));
        };
        let pourcent = |m: &IUIAutomationScrollPattern| -> Option<f64> {
            // SAFETY: appel COM sur le fil UIA.
            unsafe {
                if horizontal {
                    m.CurrentHorizontalScrollPercent()
                } else {
                    m.CurrentVerticalScrollPercent()
                }
            }
            .ok()
            .filter(|p| *p >= 0.0)
        };
        let avant = pourcent(&m);
        let n = logique::increments(pas);
        let quantite = if pas > 0 { ScrollAmount_SmallIncrement } else { ScrollAmount_SmallDecrement };
        let (qh, qv) = if horizontal { (quantite, ScrollAmount_NoAmount) } else { (ScrollAmount_NoAmount, quantite) };
        let e = Envoi(m.clone());
        let delai = DELAI_ACTION + Duration::from_millis(100 * u64::from(n));
        let faits = appel("Scroll", delai, move || {
            let m = e.prendre();
            let mut faits = 0u32;
            for _ in 0..n {
                // SAFETY: motif obtenu sur le fil UIA, appelé depuis un fil du même MTA (voir `Envoi`).
                match unsafe { m.Scroll(qh, qv) } {
                    Ok(()) => faits += 1,
                    Err(e) if faits == 0 => return Err(e),
                    // Bout atteint : on s'arrête là.
                    Err(_) => break,
                }
            }
            Ok(faits)
        })?;
        self.regler_delai(DELAI_LECTURE_MS);
        let apres = pourcent(&m);
        let position = match (avant, apres) {
            (Some(a), Some(b)) => format!(" ({} % → {} %)", logique::nombre(a), logique::nombre(b)),
            _ => String::new(),
        };
        Ok(format!("Scroll {sens} : {faits}/{n} pas de ligne{position}"))
    }
}

/// Sélectionne une option : SelectionItem, sinon Invoke, sinon l'action par défaut.
fn selectionner_option(option: &IUIAutomationElement) -> Result<&'static str, ErreurUia> {
    // SAFETY: appels COM sur le fil UIA (obtention des motifs).
    unsafe {
        if let Ok(m) = option.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(ua::UIA_SelectionItemPatternId) {
            envoyer("Select", &m, IUIAutomationSelectionItemPattern::Select)?;
            return Ok("Select");
        }
        if let Ok(m) = option.GetCurrentPatternAs::<IUIAutomationInvokePattern>(ua::UIA_InvokePatternId) {
            envoyer("Invoke", &m, IUIAutomationInvokePattern::Invoke)?;
            return Ok("Invoke");
        }
        if let Ok(m) =
            option.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(ua::UIA_LegacyIAccessiblePatternId)
        {
            envoyer("DoDefaultAction", &m, IUIAutomationLegacyIAccessiblePattern::DoDefaultAction)?;
            return Ok("DoDefaultAction");
        }
    }
    Err(ErreurUia::RienParti(
        "l'option ne se sélectionne pas par UI Automation (ni Select, ni Invoke, ni action par défaut) : rien n'est \
         parti"
            .into(),
    ))
}

/// Replie une liste ouverte par nous ; un échec ne change rien à l'issue (on le tait).
fn replier_sans_bruit(ec: &Option<IUIAutomationExpandCollapsePattern>) {
    if let Some(m) = ec {
        let _ = envoyer("Collapse", m, IUIAutomationExpandCollapsePattern::Collapse);
    }
}

/// La valeur affichée d'une liste déroulante, relue.
fn valeur_affichee(el: &IUIAutomationElement) -> Option<String> {
    // SAFETY: appels COM sur le fil UIA ; le BSTR est libéré par son Drop.
    let v = unsafe {
        el.GetCurrentPatternAs::<IUIAutomationValuePattern>(ua::UIA_ValuePatternId)
            .and_then(|m| m.CurrentValue())
            .map(|b| b.to_string())
    };
    v.ok().filter(|v| !v.trim().is_empty())
}

/// Le texte d'un élément par son TextPattern : le début (ou la FIN pour un terminal), borné à `max` caractères.
fn texte_par_motif(el: &IUIAutomationElement, max: usize, terminal: bool) -> Option<String> {
    // SAFETY: appels COM sur le fil UIA ; le BSTR est libéré par son Drop.
    let brut = unsafe {
        let m = el.GetCurrentPatternAs::<IUIAutomationTextPattern>(ua::UIA_TextPatternId).ok()?;
        let doc = m.DocumentRange().ok()?;
        // Un terminal : tout le tampon (sa fin est ce qui compte) ; sinon `max + 1` pour savoir s'il a été coupé.
        let n = if terminal { -1 } else { i32::try_from(max.saturating_add(1)).unwrap_or(i32::MAX) };
        doc.GetText(n).ok()?.to_string()
    };
    let t = if terminal { logique::fin_de_texte(&brut, max) } else { logique::debut_de_texte(&brut, max) };
    (!t.trim().is_empty()).then_some(t)
}

// ---------------------------------------------------------------------------------------------------------------
// Fenêtres (Win32, sans COM)

fn hwnd_de(h: Hwnd) -> HWND {
    HWND(h as *mut c_void)
}

fn fenetre_existe(h: Hwnd) -> bool {
    // SAFETY: lecture Win32 sans effet de bord ; une poignée périmée rend faux.
    unsafe { IsWindow(Some(hwnd_de(h))) }.as_bool()
}

fn classe_fenetre(h: HWND) -> String {
    let mut buf = [0u16; 256];
    // SAFETY: tampon local, sa taille passe avec la tranche.
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0).min(buf.len())])
}

fn titre_fenetre(h: HWND) -> String {
    let mut buf = [0u16; 512];
    // SAFETY: tampon local, sa taille passe avec la tranche ; InternalGetWindowText n'envoie aucun message (une appli
    // figée ne bloque pas la liste).
    let n = unsafe { InternalGetWindowText(h, &mut buf) };
    String::from_utf16_lossy(&buf[..usize::try_from(n).unwrap_or(0).min(buf.len())])
}

/// Masquée par DWM (autre bureau virtuel, appli UWP suspendue, fenêtre fantôme).
fn masquee(h: HWND) -> bool {
    let mut c: u32 = 0;
    // SAFETY: tampon local de 4 octets, taille passée exacte.
    let r = unsafe {
        DwmGetWindowAttribute(h, DWMWA_CLOAKED, &mut c as *mut u32 as *mut c_void, std::mem::size_of::<u32>() as u32)
    };
    r.is_ok() && c != 0
}

/// La boîte visible (sans l'ombre invisible de Windows 10/11), en pixels écran physiques.
fn boite_fenetre(h: HWND) -> crate::modele::Boite {
    let mut r = RECT::default();
    // SAFETY: RECT local, taille passée exacte.
    let dwm = unsafe {
        DwmGetWindowAttribute(
            h,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
    };
    if dwm.is_err() || r.right <= r.left {
        r = RECT::default();
        // SAFETY: RECT local.
        let _ = unsafe { GetWindowRect(h, &mut r) };
    }
    crate::modele::Boite { x: r.left, y: r.top, w: r.right - r.left, h: r.bottom - r.top }
}

fn pid_fenetre(h: HWND) -> u32 {
    let mut pid = 0u32;
    // SAFETY: lecture Win32 sans effet de bord dans une variable locale.
    unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
    pid
}

/// Le nom de l'exécutable d'un processus (`notepad.exe`), vide s'il est illisible (processus protégé).
fn nom_processus(pid: u32) -> String {
    if pid == 0 {
        return String::new();
    }
    // SAFETY: poignée ouverte en lecture limitée et fermée juste après ; tampon local de taille annoncée.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return String::new() };
        let mut buf = [0u16; 1024];
        let mut n = buf.len() as u32;
        let r = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n);
        let _ = CloseHandle(h);
        if r.is_err() {
            return String::new();
        }
        let chemin = String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]);
        logique::nom_fichier(&chemin).to_string()
    }
}

/// Le processus d'une fenêtre ; pour une appli UWP, celui de l'appli hébergée (pas `ApplicationFrameHost.exe`).
fn processus_de(h: HWND, classe: &str, noms: &mut HashMap<u32, String>) -> (u32, String) {
    let mut cible = h;
    if classe == "ApplicationFrameWindow" {
        // SAFETY: recherche d'une fenêtre enfant par classe (aucun message envoyé).
        let coeur = unsafe { FindWindowExW(Some(h), None, w!("Windows.UI.Core.CoreWindow"), PCWSTR::null()) };
        if let Ok(c) = coeur {
            if !c.is_invalid() {
                cible = c;
            }
        }
    }
    let pid = pid_fenetre(cible);
    let nom = noms.entry(pid).or_insert_with(|| nom_processus(pid)).clone();
    (pid, nom)
}

unsafe extern "system" fn rappel_fenetre(h: HWND, l: LPARAM) -> BOOL {
    // SAFETY: `l` porte l'adresse du Vec de `lister_fenetres`, vivant et à usage exclusif pendant EnumWindows.
    let v = unsafe { &mut *(l.0 as *mut Vec<HWND>) };
    v.push(h);
    BOOL(1)
}

/// Les fenêtres de premier niveau, de la plus en avant à la plus en arrière.
fn lister_fenetres() -> Vec<Fenetre> {
    let mut poignees: Vec<HWND> = Vec::new();
    // SAFETY: le rappel ne fait qu'ajouter au Vec dont l'adresse passe par LPARAM ; EnumWindows est synchrone : le
    // Vec vit et n'est touché que par le rappel pendant l'appel.
    unsafe {
        let _ = EnumWindows(Some(rappel_fenetre), LPARAM(&mut poignees as *mut Vec<HWND> as isize));
    }
    // SAFETY: lectures Win32 sans effet de bord.
    let premier_plan = unsafe { GetAncestor(GetForegroundWindow(), GA_ROOT) };
    let mut noms: HashMap<u32, String> = HashMap::new();
    let mut v: Vec<Fenetre> = Vec::new();
    for h in poignees {
        // SAFETY: lectures Win32 sans effet de bord sur une poignée rendue par EnumWindows (périmée : faux / 0).
        let (visible, style, reduite) =
            unsafe { (IsWindowVisible(h).as_bool(), GetWindowLongW(h, GWL_EXSTYLE) as u32, IsIconic(h).as_bool()) };
        if !visible {
            continue;
        }
        let classe = classe_fenetre(h);
        let titre = titre_fenetre(h);
        let boite = boite_fenetre(h);
        let Some(titre) = logique::titre_retenu(masquee(h), style, &titre, &classe, boite.vide(), reduite) else {
            continue;
        };
        let (pid, processus) = processus_de(h, &classe, &mut noms);
        let z = u32::try_from(v.len()).unwrap_or(u32::MAX);
        v.push(Fenetre {
            hwnd: h.0 as Hwnd,
            titre,
            classe,
            pid,
            processus,
            boite,
            active: h == premier_plan,
            reduite,
            z,
            a_agent: false,
        });
    }
    v
}

// ---------------------------------------------------------------------------------------------------------------
// Logique pure (aucun appel système) : traductions, clés, règles. Testée à part.

pub(crate) mod logique {
    use crate::modele::{score_libelle, Boite, Hwnd, Noeud};

    /// Classe des fenêtres du cadre du pilote (module poste) : jamais listées.
    pub const CLASSE_CADRE: &str = "PiloteEcranCadre";
    /// Valeur gardée au plus (caractères) : un document entier n'a rien à faire dans la carte (`ecran lire eN`).
    pub const VALEUR_MAX: usize = 4000;
    /// Nom gardé au plus (caractères).
    pub const NOM_MAX: usize = 2000;

    // Types de contrôle (UIA_*ControlTypeId).
    pub const BOUTON: i32 = 50000;
    pub const CALENDRIER: i32 = 50001;
    pub const CASE: i32 = 50002;
    pub const LISTE_DEROULANTE: i32 = 50003;
    pub const CHAMP: i32 = 50004;
    pub const LIEN: i32 = 50005;
    pub const IMAGE: i32 = 50006;
    pub const ELEMENT_LISTE: i32 = 50007;
    pub const LISTE: i32 = 50008;
    pub const MENU: i32 = 50009;
    pub const BARRE_MENUS: i32 = 50010;
    pub const ELEMENT_MENU: i32 = 50011;
    pub const PROGRESSION: i32 = 50012;
    pub const RADIO: i32 = 50013;
    pub const DEFILEMENT: i32 = 50014;
    pub const CURSEUR: i32 = 50015;
    pub const COMPTEUR: i32 = 50016;
    pub const BARRE_ETAT: i32 = 50017;
    pub const ONGLETS: i32 = 50018;
    pub const ONGLET: i32 = 50019;
    pub const TEXTE: i32 = 50020;
    pub const BARRE_OUTILS: i32 = 50021;
    pub const INFOBULLE: i32 = 50022;
    pub const ARBRE: i32 = 50023;
    pub const ELEMENT_ARBRE: i32 = 50024;
    pub const PERSONNALISE: i32 = 50025;
    pub const GROUPE: i32 = 50026;
    pub const POUCE: i32 = 50027;
    pub const GRILLE: i32 = 50028;
    pub const ELEMENT_DONNEES: i32 = 50029;
    pub const DOCUMENT: i32 = 50030;
    pub const BOUTON_PARTAGE: i32 = 50031;
    pub const FENETRE: i32 = 50032;
    pub const VOLET: i32 = 50033;
    pub const EN_TETE: i32 = 50034;
    pub const ELEMENT_EN_TETE: i32 = 50035;
    pub const TABLEAU: i32 = 50036;
    pub const BARRE_TITRE: i32 = 50037;
    pub const SEPARATEUR: i32 = 50038;
    pub const ZOOM_SEMANTIQUE: i32 = 50039;
    pub const BARRE_APPLI: i32 = 50040;

    // États (ToggleState, ExpandCollapseState).
    pub const BASCULE_DECOCHE: i32 = 0;
    pub const BASCULE_COCHE: i32 = 1;
    pub const BASCULE_MIXTE: i32 = 2;
    pub const DEPLIE_REPLIE: i32 = 0;
    pub const DEPLIE_DEPLIE: i32 = 1;
    pub const DEPLIE_PARTIEL: i32 = 2;
    pub const DEPLIE_FEUILLE: i32 = 3;

    // États MSAA (LegacyIAccessible.State).
    pub const STATE_SYSTEM_CHECKED: u32 = 0x10;
    pub const STATE_SYSTEM_MIXED: u32 = 0x20;
    pub const STATE_SYSTEM_READONLY: u32 = 0x40;
    pub const STATE_SYSTEM_PROTECTED: u32 = 0x2000_0000;

    // Styles étendus de fenêtre (GWL_EXSTYLE).
    pub const WS_EX_TRANSPARENT: u32 = 0x20;
    pub const WS_EX_TOOLWINDOW: u32 = 0x80;
    pub const WS_EX_LAYERED: u32 = 0x8_0000;

    // Codes d'erreur (HRESULT).
    pub const UIA_E_ELEMENTNOTENABLED: u32 = 0x8004_0200;
    pub const UIA_E_ELEMENTNOTAVAILABLE: u32 = 0x8004_0201;
    pub const UIA_E_NOCLICKABLEPOINT: u32 = 0x8004_0202;
    pub const UIA_E_NOTSUPPORTED: u32 = 0x8004_0204;
    pub const UIA_E_TIMEOUT: u32 = 0x8013_1505;
    pub const UIA_E_INVALIDOPERATION: u32 = 0x8013_1509;
    pub const E_INVALIDARG: u32 = 0x8007_0057;
    pub const E_NOTIMPL: u32 = 0x8000_4001;
    pub const E_ACCESSDENIED: u32 = 0x8007_0005;
    pub const E_FAIL: u32 = 0x8000_4005;
    pub const RPC_E_DISCONNECTED: u32 = 0x8001_0108;
    pub const CO_E_OBJNOTCONNECTED: u32 = 0x8004_01FD;
    pub const RPC_S_SERVER_UNAVAILABLE: u32 = 0x8007_06BA;
    pub const RPC_S_CALL_FAILED: u32 = 0x8007_06BE;

    /// Les propriétés d'un élément telles que lues dans le cache UIA.
    #[derive(Clone, Debug, Default, PartialEq)]
    pub struct Proprietes {
        pub nom: String,
        pub type_controle: i32,
        pub boite: Option<Boite>,
        pub actif: bool,
        pub focus: bool,
        pub hors_vue: bool,
        pub mot_de_passe: bool,
        pub automation_id: String,
        pub classe: String,
        pub focalisable: bool,
        pub hwnd_natif: Hwnd,
        pub runtime_id: Vec<i32>,
        pub motifs: Vec<&'static str>,
        /// Value.Value (jamais pour un secret).
        pub valeur: Option<String>,
        pub lecture_seule: Option<bool>,
        pub bascule: Option<i32>,
        pub deplie: Option<i32>,
        pub selectionne: Option<bool>,
        pub plage: Option<f64>,
        pub etat_legacy: Option<u32>,
    }

    impl Proprietes {
        pub fn a_motif(&self, m: &str) -> bool {
            self.motifs.contains(&m)
        }
    }

    /// Le rôle en français (vocabulaire de `Noeud::role`).
    pub fn role_de(t: i32) -> &'static str {
        match t {
            BOUTON | BOUTON_PARTAGE => "bouton",
            CASE => "case",
            RADIO => "radio",
            LISTE_DEROULANTE => "liste déroulante",
            CHAMP => "champ",
            LIEN => "lien",
            IMAGE => "image",
            LISTE => "liste",
            ELEMENT_LISTE | ELEMENT_DONNEES => "élément de liste",
            MENU | BARRE_MENUS => "menu",
            ELEMENT_MENU => "élément de menu",
            ONGLET => "onglet",
            TEXTE => "texte",
            DOCUMENT => "document",
            GROUPE | ONGLETS | BARRE_ETAT => "groupe",
            BARRE_OUTILS | BARRE_APPLI => "barre d'outils",
            CURSEUR => "curseur",
            COMPTEUR => "compteur",
            ARBRE => "arbre",
            ELEMENT_ARBRE => "élément d'arbre",
            TABLEAU | GRILLE | CALENDRIER => "tableau",
            EN_TETE | ELEMENT_EN_TETE => "en-tête",
            FENETRE => "fenêtre",
            VOLET => "volet",
            BARRE_TITRE => "barre de titre",
            DEFILEMENT => "barre de défilement",
            INFOBULLE => "info-bulle",
            _ => "autre",
        }
    }

    /// Les enfants de ces contrôles ne disent rien d'utile (flèches et pouce d'une barre de défilement…).
    pub fn enfants_inutiles(t: i32) -> bool {
        matches!(t, DEFILEMENT | CURSEUR | SEPARATEUR | PROGRESSION | POUCE)
    }

    /// Une option d'une liste.
    pub fn est_option(t: i32) -> bool {
        matches!(t, ELEMENT_LISTE | ELEMENT_DONNEES | ELEMENT_MENU | ELEMENT_ARBRE)
    }

    /// `ecran.py` / v3 Linux : un nom de champ qui annonce un secret (son texte n'est jamais lu).
    pub fn nom_de_secret(s: &str) -> bool {
        let t = s.to_lowercase();
        let mots: Vec<&str> = t.split(|c: char| !c.is_alphanumeric()).filter(|m| !m.is_empty()).collect();
        t.contains("mot de passe")
            || t.contains("password")
            || t.contains("passphrase")
            || t.contains("passwort")
            || t.contains("contraseña")
            || t.contains("cryptogramme")
            || mots.iter().any(|m| matches!(*m, "mdp" | "pin" | "cvv" | "cvc" | "secret" | "otp"))
    }

    /// Secret : champ mot de passe (IsPassword, état MSAA « protégé ») ou champ nommé comme tel.
    pub fn est_secret(p: &Proprietes, role: &str) -> bool {
        p.mot_de_passe
            || p.etat_legacy.is_some_and(|l| l & STATE_SYSTEM_PROTECTED != 0)
            || (role == "champ" && nom_de_secret(&p.nom))
    }

    /// Les états en français (vocabulaire de `Noeud::etats`).
    pub fn etats_de(p: &Proprietes, role: &str, secret: bool) -> Vec<String> {
        let mut v: Vec<&str> = vec![];
        if p.focus {
            v.push("focalisé");
        }
        if !p.actif {
            v.push("désactivé");
        }
        if role == "radio" {
            // Un bouton radio dit « coché » par SelectionItem (UIA), parfois par Toggle ou par l'état MSAA.
            let coche = p
                .selectionne
                .or(p.bascule.map(|b| b == BASCULE_COCHE))
                .or(p.etat_legacy.map(|l| l & STATE_SYSTEM_CHECKED != 0));
            match coche {
                Some(true) => v.push("coché"),
                Some(false) => v.push("décoché"),
                None => {}
            }
        } else if let Some(b) = p.bascule {
            match b {
                BASCULE_DECOCHE => v.push("décoché"),
                BASCULE_COCHE => v.push("coché"),
                BASCULE_MIXTE => v.push("mixte"),
                _ => {}
            }
        } else if role == "case" {
            if let Some(l) = p.etat_legacy {
                v.push(if l & STATE_SYSTEM_MIXED != 0 {
                    "mixte"
                } else if l & STATE_SYSTEM_CHECKED != 0 {
                    "coché"
                } else {
                    "décoché"
                });
            }
        }
        match p.deplie {
            Some(DEPLIE_REPLIE) => v.push("replié"),
            Some(DEPLIE_DEPLIE) | Some(DEPLIE_PARTIEL) => v.push("déplié"),
            _ => {}
        }
        if role != "radio" && p.selectionne == Some(true) {
            v.push("sélectionné");
        }
        let seule = p
            .lecture_seule
            .unwrap_or_else(|| role == "champ" && p.etat_legacy.is_some_and(|l| l & STATE_SYSTEM_READONLY != 0));
        if seule && matches!(role, "champ" | "liste déroulante" | "curseur" | "compteur" | "cellule") {
            v.push("lecture seule");
        }
        if p.hors_vue {
            v.push("hors vue");
        }
        if secret {
            v.push("secret");
        }
        if p.focalisable {
            v.push("focalisable");
        }
        v.into_iter().map(String::from).collect()
    }

    /// Le nœud du modèle (sans `id` : le Registre le pose). Un secret n'a jamais de valeur.
    pub fn noeud_de(p: Proprietes, hwnd: Hwnd, profondeur: u16, cle: String) -> Noeud {
        let role = role_de(p.type_controle);
        let secret = est_secret(&p, role);
        let etats = etats_de(&p, role, secret);
        let valeur = if secret {
            None
        } else {
            match (&p.valeur, p.plage) {
                (Some(v), _) => Some(borner(v, VALEUR_MAX)),
                (None, Some(f)) => Some(nombre(f)),
                _ => None,
            }
        };
        let motifs = p.motifs.iter().map(|m| m.to_string()).collect();
        Noeud {
            id: String::new(),
            cle,
            hwnd,
            role: role.to_string(),
            nom: borner(p.nom.trim(), NOM_MAX),
            valeur,
            etats,
            boite: p.boite,
            profondeur,
            motifs,
            automation_id: p.automation_id,
            classe: p.classe,
        }
    }

    /// Une boîte depuis un RECT (gauche, haut, droite, bas) ; vide = aucune.
    pub fn boite_de(gauche: i32, haut: i32, droite: i32, bas: i32) -> Option<Boite> {
        let b = Boite { x: gauche, y: haut, w: droite.saturating_sub(gauche), h: bas.saturating_sub(haut) };
        (!b.vide()).then_some(b)
    }

    /// La clé d'un élément : `0x<hwnd>:<RuntimeId en hexa séparé par des points>`.
    pub fn cle_de(hwnd: Hwnd, rid: &[i32]) -> String {
        let r: Vec<String> = rid.iter().map(|x| format!("{x:x}")).collect();
        format!("0x{hwnd:x}:{}", r.join("."))
    }

    /// Sans RuntimeId : le chemin d'indices depuis la racine.
    pub fn cle_par_chemin(hwnd: Hwnd, chemin: &str) -> String {
        format!("0x{hwnd:x}:~{chemin}")
    }

    /// Sans RuntimeId, hors d'un arbre (au point, focus).
    pub fn cle_hors_arbre(hwnd: Hwnd, ou: &str) -> String {
        format!("0x{hwnd:x}:@{ou}")
    }

    /// `(fenêtre, RuntimeId)` d'une clé ; RuntimeId vide pour une clé par chemin ou par point.
    pub fn analyser_cle(cle: &str) -> Option<(Hwnd, Vec<i32>)> {
        let (h, reste) = cle.strip_prefix("0x")?.split_once(':')?;
        let hwnd = u64::from_str_radix(h, 16).ok()? as Hwnd;
        let rid_txt = reste.split(['~', '@']).next().unwrap_or("");
        if rid_txt.is_empty() {
            return Some((hwnd, vec![]));
        }
        let rid = rid_txt
            .split('.')
            .map(|x| u32::from_str_radix(x, 16).ok().map(|v| v as i32))
            .collect::<Option<Vec<i32>>>()?;
        Some((hwnd, rid))
    }

    /// Au plus `n` caractères (`…` si coupé).
    pub fn borner(s: &str, n: usize) -> String {
        if s.chars().nth(n).is_some() {
            format!("{}…", s.chars().take(n).collect::<String>())
        } else {
            s.to_string()
        }
    }

    /// Un nombre lisible : `85`, `0.5`, `12.346`.
    pub fn nombre(f: f64) -> String {
        if !f.is_finite() {
            return f.to_string();
        }
        if f.fract() == 0.0 && f.abs() < 1e15 {
            return format!("{}", f as i64);
        }
        let s = format!("{f:.3}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }

    /// `bouton « Valider »`.
    pub fn resume(role: &str, nom: &str) -> String {
        let nom = nom.trim();
        if nom.is_empty() {
            role.to_string()
        } else {
            format!("{role} « {} »", borner(nom, 60))
        }
    }

    pub fn etat_bascule(t: Option<i32>) -> &'static str {
        match t {
            Some(BASCULE_COCHE) => "coché",
            Some(BASCULE_DECOCHE) => "décoché",
            Some(BASCULE_MIXTE) => "mixte",
            _ => "état non relu",
        }
    }

    pub fn etat_deplie(t: Option<i32>) -> &'static str {
        match t {
            Some(DEPLIE_DEPLIE) | Some(DEPLIE_PARTIEL) => "déplié",
            Some(DEPLIE_REPLIE) => "replié",
            Some(DEPLIE_FEUILLE) => "rien à déplier",
            _ => "état non relu",
        }
    }

    pub fn sens_defilement(horizontal: bool, pas: i32) -> &'static str {
        match (horizontal, pas >= 0) {
            (false, true) => "vers le bas",
            (false, false) => "vers le haut",
            (true, true) => "vers la droite",
            (true, false) => "vers la gauche",
        }
    }

    /// Un cran de molette ≈ 3 lignes (réglage par défaut de Windows) ; 50 crans au plus.
    pub fn increments(pas: i32) -> u32 {
        pas.unsigned_abs().min(50) * 3
    }

    /// L'option dont le libellé correspond le mieux (exact > commence par > contient ; la première à égalité).
    pub fn meilleure_option<'a>(noms: impl Iterator<Item = &'a str>, libelle: &str) -> Option<usize> {
        let mut meilleur: Option<(f64, usize)> = None;
        for (i, n) in noms.enumerate() {
            let s = score_libelle(n, libelle);
            if s > 0.0 && meilleur.is_none_or(|(m, _)| s > m) {
                meilleur = Some((s, i));
            }
        }
        meilleur.map(|(_, i)| i)
    }

    /// Un terminal (conhost, Windows Terminal, mintty…) : son texte utile est à la FIN du tampon.
    pub fn est_terminal(classe_fenetre: &str, classe_element: &str, processus: &str) -> bool {
        let p = processus.to_ascii_lowercase();
        matches!(
            classe_fenetre,
            "ConsoleWindowClass"
                | "CASCADIA_HOSTING_WINDOW_CLASS"
                | "PseudoConsoleWindow"
                | "mintty"
                | "VirtualConsoleClass"
        ) || classe_element == "TermControl"
            || classe_element.contains("xterm")
            || matches!(
                p.as_str(),
                "windowsterminal.exe"
                    | "conhost.exe"
                    | "openconsole.exe"
                    | "mintty.exe"
                    | "alacritty.exe"
                    | "wezterm-gui.exe"
                    | "putty.exe"
                    | "kitty.exe"
            )
    }

    /// Le début d'un texte, au plus `max` caractères (`…` si coupé) ; fins de ligne `\n`.
    pub fn debut_de_texte(t: &str, max: usize) -> String {
        let t = t.replace("\r\n", "\n");
        borner(&t, max)
    }

    /// La FIN d'un texte (terminal), blancs finaux retirés, au plus `max` caractères (`…` devant si coupé).
    pub fn fin_de_texte(t: &str, max: usize) -> String {
        let t = t.replace("\r\n", "\n");
        let t = t.trim_end();
        let n = t.chars().count();
        if n <= max {
            t.to_string()
        } else {
            format!("…{}", t.chars().skip(n - max).collect::<String>())
        }
    }

    /// Le nom de fichier d'un chemin Windows.
    pub fn nom_fichier(chemin: &str) -> &str {
        chemin.rsplit(['\\', '/']).next().unwrap_or("")
    }

    /// Un titre pour une fenêtre sans titre de classe connue.
    pub fn titre_connu(classe: &str) -> Option<&'static str> {
        match classe {
            "Shell_TrayWnd" => Some("Barre des tâches"),
            "Shell_SecondaryTrayWnd" => Some("Barre des tâches (écran secondaire)"),
            _ => None,
        }
    }

    /// Une fenêtre visible est-elle listée, et sous quel titre ? Non si : masquée par DWM, calque traversable par la
    /// souris (`WS_EX_LAYERED | WS_EX_TRANSPARENT` : superpositions, cadre du pilote), cadre du pilote, de taille
    /// nulle sans être réduite. Titrée : oui (fenêtre-outil comprise). Sans titre (fenêtre-outil ou non) : seulement
    /// une classe connue (la barre des tâches, fenêtre-outil sans titre, reste lisible exprès).
    pub fn titre_retenu(
        masquee: bool,
        style_etendu: u32,
        titre: &str,
        classe: &str,
        vide: bool,
        reduite: bool,
    ) -> Option<String> {
        let traversable = style_etendu & WS_EX_LAYERED != 0 && style_etendu & WS_EX_TRANSPARENT != 0;
        if masquee || traversable || classe == CLASSE_CADRE || (vide && !reduite) {
            return None;
        }
        let titre = titre.trim();
        if !titre.is_empty() {
            return Some(titre.to_string());
        }
        titre_connu(classe).map(String::from)
    }

    /// L'appli a refusé avant d'agir : rien n'est parti (le barreau suivant peut agir).
    pub fn refus_net(code: u32) -> bool {
        matches!(code, UIA_E_ELEMENTNOTENABLED | UIA_E_NOTSUPPORTED | E_INVALIDARG | E_NOTIMPL | E_ACCESSDENIED)
    }

    /// L'élément (ou son appli) n'est plus là.
    pub fn non_disponible(code: u32) -> bool {
        matches!(
            code,
            UIA_E_ELEMENTNOTAVAILABLE
                | RPC_E_DISCONNECTED
                | CO_E_OBJNOTCONNECTED
                | RPC_S_SERVER_UNAVAILABLE
                | RPC_S_CALL_FAILED
        )
    }

    /// Le nom officiel et le sens d'un code connu.
    pub fn nom_code(code: u32) -> Option<(&'static str, &'static str)> {
        Some(match code {
            UIA_E_ELEMENTNOTENABLED => ("UIA_E_ELEMENTNOTENABLED", "l'élément est désactivé"),
            UIA_E_ELEMENTNOTAVAILABLE => ("UIA_E_ELEMENTNOTAVAILABLE", "l'élément n'existe plus"),
            UIA_E_NOCLICKABLEPOINT => ("UIA_E_NOCLICKABLEPOINT", "aucun point cliquable"),
            UIA_E_NOTSUPPORTED => ("UIA_E_NOTSUPPORTED", "non pris en charge par l'appli"),
            UIA_E_TIMEOUT => ("UIA_E_TIMEOUT", "l'appli n'a pas répondu à temps"),
            UIA_E_INVALIDOPERATION => ("UIA_E_INVALIDOPERATION", "opération refusée dans l'état actuel"),
            E_INVALIDARG => ("E_INVALIDARG", "argument refusé par l'appli"),
            E_NOTIMPL => ("E_NOTIMPL", "non implémenté par l'appli"),
            E_ACCESSDENIED => ("E_ACCESSDENIED", "accès refusé (appli lancée en administrateur ?)"),
            E_FAIL => ("E_FAIL", "échec sans précision de l'appli"),
            RPC_E_DISCONNECTED => ("RPC_E_DISCONNECTED", "l'appli s'est déconnectée"),
            CO_E_OBJNOTCONNECTED => ("CO_E_OBJNOTCONNECTED", "objet déconnecté de son appli"),
            RPC_S_SERVER_UNAVAILABLE => ("RPC_S_SERVER_UNAVAILABLE", "processus de l'appli injoignable (fermé ?)"),
            RPC_S_CALL_FAILED => ("RPC_S_CALL_FAILED", "l'appel à l'appli a échoué (processus fermé ?)"),
            _ => return None,
        })
    }

    /// Jamais un code nu : `UIA_E_TIMEOUT (0x80131505) : l'appli n'a pas répondu à temps`.
    pub fn texte_code(code: u32, message: &str) -> String {
        match nom_code(code) {
            Some((nom, sens)) => format!("{nom} (0x{code:08X}) : {sens}"),
            None => {
                let m = message.trim();
                if m.is_empty() {
                    format!("erreur 0x{code:08X} (sans description)")
                } else {
                    format!("erreur 0x{code:08X} : {m}")
                }
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn champ(nom: &str) -> Proprietes {
            Proprietes { nom: nom.into(), type_controle: CHAMP, actif: true, ..Default::default() }
        }

        #[test]
        fn roles_en_francais() {
            assert_eq!(role_de(BOUTON), "bouton");
            assert_eq!(role_de(BOUTON_PARTAGE), "bouton");
            assert_eq!(role_de(CHAMP), "champ");
            assert_eq!(role_de(LISTE_DEROULANTE), "liste déroulante");
            assert_eq!(role_de(ELEMENT_DONNEES), "élément de liste");
            assert_eq!(role_de(ONGLET), "onglet");
            assert_eq!(role_de(ONGLETS), "groupe");
            assert_eq!(role_de(FENETRE), "fenêtre");
            assert_eq!(role_de(BARRE_TITRE), "barre de titre");
            assert_eq!(role_de(DEFILEMENT), "barre de défilement");
            assert_eq!(role_de(INFOBULLE), "info-bulle");
            assert_eq!(role_de(PERSONNALISE), "autre");
            assert_eq!(role_de(0), "autre");
            // Tout le vocabulaire rendu est celui de `Noeud::role`.
            let vocabulaire = [
                "bouton",
                "champ",
                "case",
                "radio",
                "liste déroulante",
                "liste",
                "élément de liste",
                "menu",
                "élément de menu",
                "onglet",
                "lien",
                "texte",
                "document",
                "groupe",
                "barre d'outils",
                "curseur",
                "compteur",
                "arbre",
                "élément d'arbre",
                "tableau",
                "cellule",
                "en-tête",
                "image",
                "fenêtre",
                "volet",
                "barre de titre",
                "barre de défilement",
                "info-bulle",
                "autre",
            ];
            for t in 49990..50050 {
                assert!(vocabulaire.contains(&role_de(t)), "{t} → {}", role_de(t));
            }
        }

        #[test]
        fn etats_en_francais() {
            let mut p = Proprietes {
                type_controle: CASE,
                actif: false,
                focus: true,
                bascule: Some(BASCULE_COCHE),
                focalisable: true,
                hors_vue: true,
                ..Default::default()
            };
            assert_eq!(etats_de(&p, "case", false), vec!["focalisé", "désactivé", "coché", "hors vue", "focalisable"]);
            p.bascule = Some(BASCULE_MIXTE);
            assert!(etats_de(&p, "case", false).contains(&"mixte".to_string()));
            // Case sans motif Toggle : l'état MSAA.
            let p = Proprietes { actif: true, etat_legacy: Some(STATE_SYSTEM_CHECKED), ..Default::default() };
            assert_eq!(etats_de(&p, "case", false), vec!["coché"]);
            let p = Proprietes { actif: true, etat_legacy: Some(0), ..Default::default() };
            assert_eq!(etats_de(&p, "case", false), vec!["décoché"]);
            // Radio : SelectionItem dit coché, jamais « sélectionné ».
            let p = Proprietes { actif: true, selectionne: Some(true), ..Default::default() };
            assert_eq!(etats_de(&p, "radio", false), vec!["coché"]);
            let p = Proprietes { actif: true, selectionne: Some(false), ..Default::default() };
            assert_eq!(etats_de(&p, "radio", false), vec!["décoché"]);
            // Élément de liste sélectionné, liste déroulante repliée, champ en lecture seule.
            let p = Proprietes { actif: true, selectionne: Some(true), ..Default::default() };
            assert_eq!(etats_de(&p, "élément de liste", false), vec!["sélectionné"]);
            let p = Proprietes { actif: true, deplie: Some(DEPLIE_REPLIE), ..Default::default() };
            assert_eq!(etats_de(&p, "liste déroulante", false), vec!["replié"]);
            let p = Proprietes { actif: true, deplie: Some(DEPLIE_PARTIEL), ..Default::default() };
            assert_eq!(etats_de(&p, "élément d'arbre", false), vec!["déplié"]);
            let p = Proprietes { actif: true, deplie: Some(DEPLIE_FEUILLE), ..Default::default() };
            assert!(etats_de(&p, "élément d'arbre", false).is_empty());
            let p = Proprietes { actif: true, lecture_seule: Some(true), ..Default::default() };
            assert_eq!(etats_de(&p, "champ", false), vec!["lecture seule"]);
            assert!(etats_de(&p, "lien", false).is_empty(), "lecture seule : seulement pour les saisies");
            let p = Proprietes { actif: true, etat_legacy: Some(STATE_SYSTEM_READONLY), ..Default::default() };
            assert_eq!(etats_de(&p, "champ", false), vec!["lecture seule"]);
            assert_eq!(etats_de(&champ("x"), "champ", true), vec!["secret"]);
        }

        #[test]
        fn secret_jamais_de_valeur() {
            let mut p = champ("Mot de passe");
            p.valeur = Some("ne-doit-pas-sortir".into());
            assert!(est_secret(&p, "champ"));
            let n = noeud_de(p, 0x10, 2, "0x10:2a".into());
            assert_eq!(n.valeur, None);
            assert!(n.est_secret());
            let mut p = champ("Identifiant");
            p.mot_de_passe = true;
            p.valeur = Some("x".into());
            assert_eq!(noeud_de(p, 1, 0, "k".into()).valeur, None);
            let mut p = champ("Saisie");
            p.etat_legacy = Some(STATE_SYSTEM_PROTECTED);
            assert!(est_secret(&p, "champ"));
            assert!(est_secret(&champ("Code PIN"), "champ"));
            assert!(est_secret(&champ("CVV"), "champ"));
            assert!(!est_secret(&champ("Nom du client"), "champ"));
            assert!(!est_secret(&champ("Spinner"), "champ"), "« pin » doit être un mot entier");
            // Un lien « Mot de passe oublié ? » n'est pas un secret (seulement les champs).
            let lien = Proprietes { nom: "Mot de passe oublié ?".into(), type_controle: LIEN, ..Default::default() };
            assert!(!est_secret(&lien, "lien"));
        }

        #[test]
        fn noeud_complet() {
            let p = Proprietes {
                nom: "  Volume  ".into(),
                type_controle: CURSEUR,
                actif: true,
                plage: Some(42.0),
                motifs: vec!["range", "legacy"],
                automation_id: "vol".into(),
                classe: "Slider".into(),
                boite: boite_de(10, 20, 110, 40),
                ..Default::default()
            };
            let n = noeud_de(p, 0x2b, 3, cle_de(0x2b, &[42, 0x2b, -1]));
            assert_eq!(n.role, "curseur");
            assert_eq!(n.nom, "Volume");
            assert_eq!(n.valeur.as_deref(), Some("42"));
            assert_eq!(n.motifs, vec!["range", "legacy"]);
            assert_eq!(n.boite, Some(Boite { x: 10, y: 20, w: 100, h: 20 }));
            assert_eq!(n.cle, "0x2b:2a.2b.ffffffff");
            assert_eq!(n.profondeur, 3);
            assert!(n.id.is_empty());
            assert_eq!(boite_de(5, 5, 5, 9), None);
            let mut p = champ("Note");
            p.valeur = Some("x".repeat(VALEUR_MAX + 10));
            let v = noeud_de(p, 1, 0, "k".into()).valeur.unwrap_or_default();
            assert_eq!(v.chars().count(), VALEUR_MAX + 1);
            assert!(v.ends_with('…'));
        }

        #[test]
        fn cles() {
            assert_eq!(cle_de(0x3a0b2c, &[0x2a, 0x3a0b2c, 4, 1]), "0x3a0b2c:2a.3a0b2c.4.1");
            assert_eq!(analyser_cle("0x3a0b2c:2a.3a0b2c.4.1"), Some((0x3a0b2c, vec![0x2a, 0x3a0b2c, 4, 1])));
            assert_eq!(analyser_cle(&cle_de(0x10, &[-1, 7])), Some((0x10, vec![-1, 7])));
            assert_eq!(analyser_cle(&cle_par_chemin(0x10, "0.3.1")), Some((0x10, vec![])));
            assert_eq!(analyser_cle(&cle_hors_arbre(0x10, "12,34")), Some((0x10, vec![])));
            assert_eq!(analyser_cle("0x10:2a.7~0.1"), Some((0x10, vec![0x2a, 7])), "clé dédoublée");
            assert_eq!(analyser_cle("e12"), None);
            assert_eq!(analyser_cle("0x10"), None);
            assert_eq!(analyser_cle("0x10:zz"), None);
        }

        #[test]
        fn textes_et_nombres() {
            assert_eq!(nombre(85.0), "85");
            assert_eq!(nombre(0.5), "0.5");
            assert_eq!(nombre(12.3456), "12.346");
            assert_eq!(nombre(-3.0), "-3");
            assert_eq!(debut_de_texte("a\r\nb", 10), "a\nb");
            assert_eq!(debut_de_texte("abcdef", 3), "abc…");
            assert_eq!(fin_de_texte("PS C:\\> dir\r\nfin   \r\n\r\n      \r\n", 100), "PS C:\\> dir\nfin");
            assert_eq!(fin_de_texte("abcdef\n\n", 3), "…def");
            assert_eq!(borner("éèà", 2), "éè…");
            assert_eq!(borner("éè", 2), "éè");
            assert_eq!(nom_fichier("C:\\Windows\\System32\\notepad.exe"), "notepad.exe");
            assert_eq!(nom_fichier("notepad.exe"), "notepad.exe");
            assert_eq!(resume("bouton", " Valider "), "bouton « Valider »");
            assert_eq!(resume("champ", ""), "champ");
            assert_eq!(increments(5), 15);
            assert_eq!(increments(-2), 6);
            assert_eq!(increments(1000), 150);
            assert_eq!(sens_defilement(false, -1), "vers le haut");
            assert_eq!(etat_bascule(Some(BASCULE_COCHE)), "coché");
            assert_eq!(etat_deplie(None), "état non relu");
        }

        #[test]
        fn terminaux() {
            assert!(est_terminal("CASCADIA_HOSTING_WINDOW_CLASS", "TermControl", "WindowsTerminal.exe"));
            assert!(est_terminal("ConsoleWindowClass", "", ""));
            assert!(est_terminal("", "", "OpenConsole.exe"));
            assert!(!est_terminal("Notepad", "RichEditD2DPT", "notepad.exe"));
        }

        #[test]
        fn fenetres_retenues() {
            let outil = WS_EX_TOOLWINDOW;
            assert_eq!(titre_retenu(false, 0, " Bloc-notes ", "Notepad", false, false), Some("Bloc-notes".into()));
            assert_eq!(titre_retenu(true, 0, "Calculatrice", "ApplicationFrameWindow", false, false), None);
            assert_eq!(titre_retenu(false, outil, "", "Tooltip", false, false), None, "outil sans titre");
            assert_eq!(titre_retenu(false, outil, "Palette", "Outil", false, false), Some("Palette".into()));
            assert_eq!(titre_retenu(false, outil, "", "Shell_TrayWnd", false, false), Some("Barre des tâches".into()));
            assert_eq!(titre_retenu(false, 0, "", "WorkerW", false, false), None);
            assert_eq!(titre_retenu(false, 0, "Cadre", CLASSE_CADRE, false, false), None);
            let calque = WS_EX_LAYERED | WS_EX_TRANSPARENT | outil;
            assert_eq!(titre_retenu(false, calque, "Superposition", "Overlay", false, false), None);
            assert_eq!(titre_retenu(false, WS_EX_LAYERED, "Lecteur", "X", false, false), Some("Lecteur".into()));
            assert_eq!(titre_retenu(false, 0, "Vide", "X", true, false), None);
            assert_eq!(titre_retenu(false, 0, "Réduite", "X", true, true), Some("Réduite".into()));
        }

        #[test]
        fn erreurs_et_options() {
            assert!(refus_net(UIA_E_ELEMENTNOTENABLED) && refus_net(UIA_E_NOTSUPPORTED) && refus_net(E_ACCESSDENIED));
            assert!(!refus_net(UIA_E_TIMEOUT), "délai dépassé : peut-être parti");
            assert!(!refus_net(UIA_E_ELEMENTNOTAVAILABLE), "disparu pendant l'action : peut-être parti");
            assert!(non_disponible(UIA_E_ELEMENTNOTAVAILABLE) && !non_disponible(E_FAIL));
            assert_eq!(texte_code(UIA_E_TIMEOUT, ""), "UIA_E_TIMEOUT (0x80131505) : l'appli n'a pas répondu à temps");
            assert_eq!(texte_code(0x8000_FFFF, " Catastrophe "), "erreur 0x8000FFFF : Catastrophe");
            assert_eq!(texte_code(0x8000_FFFF, ""), "erreur 0x8000FFFF (sans description)");
            let noms = ["France", "Belgique", "Belgique (Flandre)", "Allemagne"];
            assert_eq!(meilleure_option(noms.iter().copied(), "belgique"), Some(1));
            assert_eq!(meilleure_option(noms.iter().copied(), "flandre"), Some(2));
            assert_eq!(meilleure_option(noms.iter().copied(), "Espagne"), None);
            assert!(est_option(ELEMENT_LISTE) && !est_option(BOUTON));
            assert!(enfants_inutiles(DEFILEMENT) && !enfants_inutiles(GROUPE));
        }
    }
}
