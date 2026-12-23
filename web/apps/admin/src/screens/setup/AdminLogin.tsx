// La connexion de l'administration : une instance sans administrateur mène à la première installation.
import { LoginRoute } from '@arcmail/ui/app';
import { useQuery } from '@tanstack/react-query';
import { Navigate } from '@tanstack/react-router';
import { t } from '../../shell/strings.ts';
import { setupQuery } from './api.ts';

export function AdminLogin() {
  if (useQuery(setupQuery).data?.needed) return <Navigate to={'/setup' as never} replace />;
  return <LoginRoute brand={t.brand} />;
}
