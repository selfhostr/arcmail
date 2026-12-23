// Les formes de l'API, tirées de docs/openapi.json (`pnpm --filter @arcmail/api gen`).
import type { components } from './schema.ts';

type S = components['schemas'];
export type Schemas = S;

export type Account = S['Account'];
export type Alert = S['Alert'];
export type ApiToken = S['ApiToken'];
export type Archive = S['Archive'];
export type Attachment = S['Attachment'];
export type AttachmentKind = S['AttachmentKind'];
export type EmailAddress = S['EmailAddress'];
export type Folder = S['Folder'];
export type Hold = S['Hold'];
export type Job = S['Job'];
export type JournalEntry = S['JournalEntry'];
export type Me = S['Me'];
export type Membership = S['Membership'];
export type Message = S['Message'];
export type MessageLocation = S['MessageLocation'];
export type MessageSummary = S['MessageSummary'];
export type MessagePage = S['MessagePage'];
export type Role = S['Role'];
export type SearchHit = S['SearchHit'];
export type SearchRequest = S['SearchRequest'];
export type SearchResults = S['SearchResults'];
export type Settings = S['Settings'];
export type Stats = S['Stats'];
export type SyncStatus = S['SyncStatus'];
export type SyncRun = S['SyncRun'];
export type Tenant = S['Tenant'];
export type User = S['User'];
