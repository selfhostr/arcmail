// Le lecteur de PDF de Chromium exécute les scripts d'un document dès qu'il s'affiche : boîtes de dialogue sur
// la page d'Arcmail, demande de saisie, courriel préparé. Il ne marche pas dans un cadre `sandbox` et ne se règle
// pas. On cherche donc un script avant d'afficher, et dans le doute on demande.

const TEXT = new TextDecoder('latin1');
/** Contenu décompressé lu en tout. Au-delà, on ne sait pas. */
const MAX_INFLATED = 64 * 1024 * 1024;

/** `/J#53` s'écrit aussi `/JS`. */
const plain = (s: string) =>
  s.replace(/#([0-9a-f]{2})/gi, (_, hex) => String.fromCharCode(Number.parseInt(hex, 16)));

const hasScript = (s: string) => /\/(?:JavaScript|JS|XFA)(?![A-Za-z0-9])/.test(plain(s));

/** Le contenu décompressé, ou `null` s'il ne se lit pas ou pèse plus que `max`. */
async function inflate(data: Uint8Array<ArrayBuffer>, max: number): Promise<Uint8Array | null> {
  const reader = new Blob([data]).stream().pipeThrough(new DecompressionStream('deflate')).getReader();
  const chunks: Uint8Array[] = [];
  let size = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      size += value.length;
      if (size > max) {
        await reader.cancel();
        return null;
      }
      chunks.push(value);
    }
  } catch {
    return null;
  }
  const all = new Uint8Array(size);
  let at = 0;
  for (const chunk of chunks) {
    all.set(chunk, at);
    at += chunk.length;
  }
  return all;
}

/** Vrai si le PDF contient un script, ou si une partie où il pourrait s'en trouver ne se lit pas. */
export async function mayRunScript(bytes: Uint8Array<ArrayBuffer>): Promise<boolean> {
  const text = TEXT.decode(bytes);
  if (hasScript(text)) return true;
  // Les objets peuvent être rangés, compressés, dans des flux qui portent `/N` et `/First`.
  let left = MAX_INFLATED;
  for (const found of text.matchAll(/stream(\r\n|\n|\r)/g)) {
    if (text.slice(found.index - 3, found.index) === 'end') continue;
    const before = text.slice(Math.max(0, found.index - 4096), found.index);
    const dict = plain(before.slice(Math.max(0, before.lastIndexOf(' obj'))));
    if (!/\/First(?![A-Za-z])/.test(dict) || !/\/N(?![A-Za-z])/.test(dict)) continue;
    const start = found.index + found[0].length;
    const end = text.indexOf('endstream', start);
    if (end < 0) return true;
    if (!/\/Filter/.test(dict)) continue;
    if (
      !/\/Filter\s*(?:\/FlateDecode|\[\s*\/FlateDecode\s*\])/.test(dict) ||
      /\/(?:DecodeParms|DP)/.test(dict)
    )
      return true;
    let content: Uint8Array | null = null;
    // La fin de ligne avant `endstream` n'appartient pas aux données, ou si.
    for (const trim of [1, 2, 0]) {
      content ??= await inflate(bytes.slice(start, end - trim), left);
    }
    if (!content) return true;
    left -= content.length;
    if (hasScript(TEXT.decode(content))) return true;
  }
  return false;
}
