import {
  DomainError,
  isUserRole,
  requireValidTenantId,
} from '../../domain/src/index.js';
import type { TenantRecord, UserRecord } from '../../domain/src/index.js';
import type { QueryExecutor } from './client.js';

interface TenantRow extends Record<string, unknown> {
  readonly id: string;
  readonly name: string;
}

interface UserRow extends Record<string, unknown> {
  readonly id: string;
  readonly tenant_id: string;
  readonly email: string;
  readonly role: string;
}

const INSERT_TENANT_SQL =
  'INSERT INTO tenants (id, name) VALUES ($1, $2) RETURNING id, name';

const SELECT_TENANT_SQL = 'SELECT id, name FROM tenants WHERE id = $1';

const LIST_USERS_SQL =
  'SELECT id, tenant_id, email, role FROM users WHERE tenant_id = $1 ORDER BY email ASC';

export async function createTenant(
  db: QueryExecutor,
  id: string,
  name: string,
): Promise<TenantRecord> {
  const cleanId = requireValidTenantId(id);
  const cleanName = name.trim();
  if (cleanName.length === 0) {
    throw new DomainError('INVALID_NAME', 'Tenant name must not be empty.');
  }
  const res = await db.query<TenantRow>(INSERT_TENANT_SQL, [
    cleanId,
    cleanName,
  ]);
  const row = res.rows[0];
  if (!row) {
    throw new DomainError('DB_EMPTY', 'Insert tenant returned no row.');
  }
  return { id: row.id, name: row.name };
}

export async function getTenantById(
  db: QueryExecutor,
  id: string,
): Promise<TenantRecord | null> {
  const cleanId = requireValidTenantId(id);
  const res = await db.query<TenantRow>(SELECT_TENANT_SQL, [cleanId]);
  const row = res.rows[0];
  return row ? { id: row.id, name: row.name } : null;
}

export async function listUsersForTenant(
  db: QueryExecutor,
  tenantId: string,
): Promise<UserRecord[]> {
  const cleanTenant = requireValidTenantId(tenantId);
  const res = await db.query<UserRow>(LIST_USERS_SQL, [cleanTenant]);
  const users: UserRecord[] = [];
  for (const row of res.rows) {
    if (!isUserRole(row.role)) {
      throw new DomainError('INVALID_ROLE', `Unknown user role: ${row.role}`);
    }
    users.push({
      id: row.id,
      tenantId: row.tenant_id,
      email: row.email,
      role: row.role,
    });
  }
  return users;
}
