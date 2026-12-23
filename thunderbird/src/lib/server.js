// Ce que l'extension demande à l'API d'Arcmail. La session est le cookie de la page de connexion du serveur,
// illisible d'ici comme de tout script : l'extension ne voit ni mot de passe ni jeton.

export class ServerError extends Error {
  constructor(kind, code = "") {
    super(`${kind} ${code}`.trim());
    /** `unreachable`, `unauthorized`, `not_found`, `refused` ou `incomplete`. */
    this.kind = kind;
    this.code = code;
  }
}

export class Server {
  constructor(origin) {
    this.origin = origin;
  }

  async request(path, { signal, body } = {}) {
    let response;
    try {
      response = await fetch(`${this.origin}/api/v1${path}`, {
        credentials: "include",
        cache: "no-store",
        redirect: "error",
        signal,
        ...(body
          ? {
              method: "POST",
              headers: { "content-type": "application/json", "x-arcmail-client": "web" },
              body: JSON.stringify(body),
            }
          : {}),
      });
    } catch (e) {
      if (signal?.aborted) throw e;
      throw new ServerError("unreachable");
    }
    if (response.ok) return response;
    const data = await response.json().catch(() => null);
    const code = String(data?.error?.code ?? response.status);
    if (response.status === 401) throw new ServerError("unauthorized", code);
    if (response.status === 404) throw new ServerError("not_found", code);
    throw new ServerError("refused", code);
  }

  async json(path, options) {
    const response = await this.request(path, options);
    try {
      return await response.json();
    } catch (e) {
      if (options?.signal?.aborted) throw e;
      throw new ServerError("unreachable");
    }
  }

  me = (signal) => this.json("/auth/me", { signal });
  accounts = (tenant) => this.json(`/tenants/${encodeURIComponent(tenant)}/accounts`);
  archives = (tenant) => this.json(`/tenants/${encodeURIComponent(tenant)}/archives`);
  folders = (tenant, archive) =>
    this.json(`/tenants/${encodeURIComponent(tenant)}/archives/${Number(archive)}/folders`);
  search = (tenant, body, signal) =>
    this.json(`/tenants/${encodeURIComponent(tenant)}/search`, { body, signal });

  /** L'original entier, ou rien : un transfert coupé ne passe jamais pour un message. */
  async raw(tenant, message, size, signal) {
    const response = await this.request(
      `/tenants/${encodeURIComponent(tenant)}/messages/${Number(message)}/raw`,
      { signal },
    );
    let bytes;
    try {
      bytes = await response.arrayBuffer();
    } catch (e) {
      if (signal?.aborted) throw e;
      throw new ServerError("incomplete");
    }
    const announced = response.headers.get("content-length");
    if (announced !== null && Number(announced) !== bytes.byteLength) throw new ServerError("incomplete");
    if (size !== undefined && size !== bytes.byteLength) throw new ServerError("incomplete");
    return bytes;
  }
}
