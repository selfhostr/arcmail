// Les pièces qu'on demande de confirmer avant de les enregistrer. La liste est celle du serveur de Plimail
// (BLOCK et WARN) ; l'API d'Arcmail ne dit pas le risque, il se lit ici sur le nom seul.
const BLOCK = new Set(
  (
    'exe scr com pif bat cmd ps1 psm1 vbs vbe js jse wsf wsh msi msp mst jar hta cpl reg lnk iso img vhd vhdx ' +
    'dll apk application appx sh run dmg pkg deb rpm chm inf scf url ade adp gadget ws msc xll py pyw pyz ' +
    'pyzw pyc pyo pl ksh csh jnlp app appref-ms msu diagcab sct wsc settingcontent-ms search-ms library-ms ' +
    'website rdp'
  ).split(' '),
);
const WARN = new Set(
  'docm xlsm xlsb pptm xlam dotm xltm potm ppam sldm html htm shtml xhtml svg mht mhtml one pub rtf'.split(
    ' ',
  ),
);

// Marques de direction : elles réordonnent à l'écran ce qui les suit, jamais dans le nom.
const BIDI = /[\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g;

/** Le nom tel qu'il est, sans les marques de direction. */
export const plainName = (filename: string): string => filename.replace(BIDI, '');

export type Risk = { level: 'warn' | 'block'; ext: string | null };

export function attachmentRisk(filename: string): Risk | null {
  const name = plainName(filename);
  // Windows ignore les points et blancs de fin : `a.exe. ` reste un programme.
  const clean = name.replace(/[\s.]+$/u, '');
  const dot = clean.lastIndexOf('.');
  const ext = dot >= 0 ? clean.slice(dot + 1).toLowerCase() : '';
  const level = BLOCK.has(ext) ? 'block' : WARN.has(ext) || name !== filename ? 'warn' : null;
  return level ? { level, ext: ext ? ext.toUpperCase() : null } : null;
}

/** Enregistre un fichier comme le ferait son lien, une fois la question acceptée. */
export function saveFile(href: string, filename: string) {
  const a = document.createElement('a');
  a.href = href;
  a.download = filename;
  a.rel = 'noopener';
  document.body.append(a);
  a.click();
  a.remove();
}
