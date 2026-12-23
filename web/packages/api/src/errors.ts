// Une erreur d'appel : le code du serveur (`{error:{code,message}}`) et un message court en français. Le message
// anglais ou technique du serveur n'est montré que pour une saisie refusée, où il dit quel champ.
export class ApiError extends Error {
  readonly status: number;
  readonly code: string;
  readonly detail: string;
  /** Les précisions que le serveur joint à certains refus (`only_copies`, `years`). */
  readonly details: Record<string, unknown>;
  constructor(status: number, code: string, detail: string, details: Record<string, unknown> = {}) {
    super(shortMessage(status, code, detail));
    this.name = 'ApiError';
    this.status = status;
    this.code = code;
    this.detail = detail;
    this.details = details;
  }
}

export class NetworkError extends Error {
  constructor() {
    super('Serveur injoignable.');
    this.name = 'NetworkError';
  }
}

export function shortMessage(status: number, code: string, detail: string): string {
  if (status === 429 || code === 'too_many_requests') return 'Trop d’essais. Patientez un instant.';
  if (code === 'bad_code') return 'Code incorrect.';
  if (code === 'challenge_expired') return 'Délai dépassé. Reconnectez-vous.';
  if (detail === 'mot de passe actuel incorrect') return 'Mot de passe actuel incorrect.';
  if (status === 401) return 'Session expirée.';
  if (status === 403) return 'Accès refusé.';
  if (status === 404) return 'Introuvable.';
  if (status === 409 || status === 422 || status === 400) return detail || 'Demande refusée.';
  if (status === 413) return 'Trop volumineux.';
  if (status === 503) return 'Service momentanément indisponible.';
  return 'Erreur du serveur.';
}

/** Le message à montrer pour n'importe quelle erreur d'appel. */
export function errorMessage(error: unknown): string {
  if (error instanceof ApiError || error instanceof NetworkError) return error.message;
  return 'Une erreur est survenue.';
}
