// Les dessins de la liste qui ne sont pas dans les briques communes, repris de Plimail.
import type { ReactNode } from 'react';

function Svg({ size = 18, width = 1.6, children }: { size?: number; width?: number; children: ReactNode }) {
  return (
    <svg
      viewBox="0 0 24 24"
      width={size}
      height={size}
      fill="none"
      stroke="currentColor"
      strokeWidth={width}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      {children}
    </svg>
  );
}

export const IconPerson = () => (
  <Svg width={1.8}>
    <circle cx="12" cy="9" r="3.6" />
    <path d="M5 20c1.3-3.6 3.9-5.4 7-5.4s5.7 1.8 7 5.4" />
  </Svg>
);
export const IconCheck = ({ size }: { size?: number }) => (
  <Svg size={size ?? 14} width={1.8}>
    <path d="m5 12.5 4.5 4.5L19 7.5" />
  </Svg>
);

export const IconClip = () => (
  <Svg size={14}>
    <path d="M20 11.5 12 19.5a5 5 0 0 1-7-7l8.5-8.5a3.5 3.5 0 0 1 5 5L10 17.5a2 2 0 0 1-3-3L14.5 7" />
  </Svg>
);
export const IconAnswered = () => (
  <Svg size={14}>
    <path d="M10 8 5 12.5 10 17M5 12.5h9a5 5 0 0 1 5 5V19" />
  </Svg>
);
export const IconSort = () => (
  <Svg>
    <path d="M7 4v16M7 20l-3-3M7 20l3-3M17 20V4M17 4l-3 3M17 4l3 3" />
  </Svg>
);
export const IconFilters = () => (
  <Svg>
    <path d="M4 7h9M17 7h3M4 17h3M11 17h9" />
    <circle cx="15" cy="7" r="2" />
    <circle cx="9" cy="17" r="2" />
  </Svg>
);
/** Le dossier n'est plus sur le serveur : un nuage barré. */
export const IconGone = () => (
  <Svg size={14} width={1.8}>
    <path d="M7 18h10a4 4 0 0 0 1.5-7.7A6.5 6.5 0 0 0 8 7.5M6 10.5A4 4 0 0 0 7 18M4 4l16 16" />
  </Svg>
);
