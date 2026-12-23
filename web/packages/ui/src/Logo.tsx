// L'arche : une enveloppe ouverte dont le rabat forme un arc. Même tracé que `docs/assets/` et les favicons.
export const ARCH = 'M13 31V47a4 4 0 0 0 4 4H47a4 4 0 0 0 4-4V31A19 19 0 0 0 13 31L32 44 51 31';

export function Logo({ size = 28 }: { size?: number }) {
  return (
    <svg aria-hidden="true" width={size} height={size} viewBox="8 8 48 48" fill="none">
      <path d={ARCH} stroke="currentColor" strokeWidth="4.5" strokeLinecap="round" strokeLinejoin="round" />
    </svg>
  );
}
