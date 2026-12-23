// Les tâches d'entretien du client : leur dernier passage, et les lancer sans attendre la nuit.
import { api, errorMessage } from '@arcmail/api';
import { Empty, Group, List, Row, RowMenu, Status } from '@arcmail/ui';
import { useQueryClient } from '@tanstack/react-query';
import { useState } from 'react';
import { dateTime, duration, useNow } from '../../format.ts';
import { active, taskState, useTasks } from '../../tasks.ts';
import { ErrorLine, Query, Working } from './parts.tsx';
import { t } from './strings.ts';

export function Tasks({ tenant }: { tenant: string }) {
  const tasks = useTasks(tenant, true);
  const client = useQueryClient();
  const [failure, setFailure] = useState<string | null>(null);
  const now = useNow(tasks.data?.some((x) => x.running_since) ?? false);
  const run = async (task: string) => {
    setFailure(null);
    try {
      await api('post', '/api/v1/tenants/{tenant}/maintenance/{task}', { path: { tenant: tenant, task } });
      await client.invalidateQueries({ queryKey: ['admin', tenant, 'maintenance'] });
    } catch (e) {
      setFailure(errorMessage(e));
    }
  };
  return (
    <Group title={t.tasks}>
      <Query query={tasks} error={t.tasksError}>
        {(all) =>
          all.length === 0 ? (
            <Empty>{t.noTasks}</Empty>
          ) : (
            <List label={t.tasks}>
              {all.map((task) => {
                const name = t.task[task.task] ?? task.task;
                const state = taskState(task);
                const hint = task.running_since ? (
                  <Working label={t.runningFor(duration((now - Date.parse(task.running_since)) / 1000))} />
                ) : task.last_finished_at ? (
                  [t.lastRun(dateTime(task.last_finished_at)), task.detail].filter(Boolean).join(' · ')
                ) : (
                  t.never
                );
                return (
                  <li key={task.task}>
                    <Row label={name} hint={hint}>
                      <Status tone={state.tone}>{state.label}</Status>
                      <RowMenu
                        label={t.actions(name)}
                        actions={[
                          {
                            id: 'run',
                            label: t.runNow,
                            disabled: active(task),
                            onAction: () => void run(task.task),
                          },
                        ]}
                      />
                    </Row>
                  </li>
                );
              })}
            </List>
          )
        }
      </Query>
      {failure && <ErrorLine>{failure}</ErrorLine>}
    </Group>
  );
}
