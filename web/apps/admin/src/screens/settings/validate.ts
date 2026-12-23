// Contrôles de saisie des listes réseau : le serveur reste juge, ceci nomme la ligne fautive.
export const lines = (text: string) =>
  text
    .split(/[\s,]+/)
    .map((l) => l.trim())
    .filter(Boolean);

const octet = '(25[0-5]|2[0-4]\\d|1?\\d?\\d)';
const ipv4 = new RegExp(`^(${octet}\\.){3}${octet}$`);

export const isIp = (v: string) => ipv4.test(v) || (v.includes(':') && /^[0-9a-f:.]+$/i.test(v));

export function isNetwork(v: string) {
  const [address = '', bits, more] = v.split('/');
  if (more !== undefined || !isIp(address)) return false;
  return bits === undefined || (/^\d+$/.test(bits) && Number(bits) <= (address.includes(':') ? 128 : 32));
}

export const isOrigin = (v: string) => /^https?:\/\/[^/\s*]+$/.test(v);
