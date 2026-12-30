export type UserRole = 'owner' | 'admin' | 'member' | 'viewer';

export type ProjectStatus = 'active' | 'archived';

export type AuditAction = 'tenant.create' | 'user.list' | 'project.create';

export interface TenantRecord {
  readonly id: string;
  readonly name: string;
}

export interface UserRecord {
  readonly id: string;
  readonly tenantId: string;
  readonly email: string;
  readonly role: UserRole;
}

export class DomainError extends Error {
  readonly code: string;

  constructor(code: string, message: string) {
    super(message);
    this.name = 'DomainError';
    this.code = code;
  }
}

export function isUserRole(raw: string): raw is UserRole {
  return raw === 'owner' || raw === 'admin' || raw === 'member' || raw === 'viewer';
}
