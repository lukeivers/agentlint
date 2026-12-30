import { DomainError } from './types.js';
import type { AuditAction, UserRole } from './types.js';

export function requireValidTenantId(tenantId: string): string {
  const trimmed = tenantId.trim();
  if (trimmed.length === 0 || trimmed.length > 64) {
    throw new DomainError('INVALID_TENANT', 'Tenant ID must be 1..64 characters.');
  }
  if (!/^[a-zA-Z0-9_-]+$/.test(trimmed)) {
    throw new DomainError('INVALID_TENANT', 'Tenant ID contains disallowed chars.');
  }
  return trimmed;
}

export function canPerformAction(role: UserRole, action: AuditAction): boolean {
  if (role === 'owner') {
    return true;
  }
  if (role === 'admin') {
    return action !== 'tenant.create';
  }
  if (role === 'member') {
    return action === 'user.list' || action === 'project.create';
  }
  return action === 'user.list';
}
