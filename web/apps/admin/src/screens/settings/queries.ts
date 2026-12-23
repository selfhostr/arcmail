// Les lectures des réglages.
import { api, type Schemas } from '@arcmail/api';
import { useQuery } from '@tanstack/react-query';

export type MaintenanceSettings = Schemas['MaintenanceSettings'];

export const settingsKey = ['admin', 'settings'] as const;
export const maintenanceKey = ['admin', 'maintenance-settings'] as const;

export function useSettings(enabled = true) {
  return useQuery({
    queryKey: settingsKey,
    queryFn: ({ signal }) => api('get', '/api/v1/settings', { signal }),
    enabled,
  });
}

export function useMaintenanceSettings(enabled = true) {
  return useQuery({
    queryKey: maintenanceKey,
    queryFn: ({ signal }) => api('get', '/api/v1/maintenance/settings', { signal }),
    enabled,
  });
}
