import {
  canPerformAction,
  DomainError,
  requireValidTenantId,
} from '../../domain/src/index.js';
import type { UserRole } from '../../domain/src/index.js';
import { listUsersForTenant } from '../../db/src/index.js';
import type { QueryExecutor } from '../../db/src/index.js';

export interface RequestContext {
  readonly tenantId: string;
  readonly role: UserRole;
  readonly actorEmail?: string;
}

export interface ApiRequest {
  readonly method: string;
  readonly path: string;
  readonly body?: string;
  readonly context: RequestContext;
}

export interface ApiResponse {
  readonly status: number;
  readonly payload: Record<string, unknown>;
}

export function parseJsonBody(raw: string): Record<string, unknown> {
  let parsed: unknown;
  try {
    parsed = JSON.parse(raw);
  } catch (err: unknown) {
    const detail = err instanceof Error ? err.message : 'malformed JSON';
    throw new DomainError('INVALID_JSON', `Failed to parse JSON body: ${detail}`);
  }
  if (typeof parsed !== 'object' || parsed === null || Array.isArray(parsed)) {
    throw new DomainError('INVALID_JSON', 'JSON body must be an object.');
  }
  return parsed as Record<string, unknown>;
}

export function handleHealth(): ApiResponse {
  return { status: 200, payload: { ok: true } };
}

export async function handleListUsers(
  db: QueryExecutor,
  req: ApiRequest,
): Promise<ApiResponse> {
  if (!canPerformAction(req.context.role, 'user.list')) {
    return { status: 403, payload: { error: 'FORBIDDEN' } };
  }
  const tenantId = requireValidTenantId(req.context.tenantId);
  const users = await listUsersForTenant(db, tenantId);
  return { status: 200, payload: { tenantId, users } };
}
