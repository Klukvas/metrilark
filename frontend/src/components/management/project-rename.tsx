"use client";

import { formText } from "@/components/management/organization-queries";
import { ActionFeedback, buttonClass, Field, formLayoutClass, primaryButtonClass } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { useServices } from "@/lib/services";

type Project = components["schemas"]["Project"];

/**
 * The name of one project and the button that saves it. Inline on the
 * project's own settings page; in a dialog (with «Отмена» and the field
 * focused) when it is opened from the list of projects.
 */
export function ProjectRenameForm({ organizationId, project, onChange, onCancel, onDone }: {
  readonly organizationId: string;
  readonly project: Project;
  readonly onChange: () => Promise<void>;
  /** Present in a dialog: the secondary button that leaves without saving. */
  readonly onCancel?: () => void;
  /** After the rename is saved and the lists are read again. */
  readonly onDone?: () => void;
}) {
  const { api } = useServices();
  const action = useAction();
  const path = { org_id: organizationId, project_id: project.id };
  const inDialog = onCancel !== undefined;
  return <form className={formLayoutClass} onSubmit={(event) => {
    event.preventDefault();
    const name = formText(new FormData(event.currentTarget), "name");
    void action.run(async () => {
      unwrap(await api.PATCH("/v1/orgs/{org_id}/projects/{project_id}", { params: { path }, body: { name } }));
      await onChange();
      onDone?.();
    });
  }}>
    <Field label="Название проекта" aria-label={`Название проекта ${project.name}`} name="name" defaultValue={project.name} autoComplete="off" required maxLength={100} error={action.fieldError("name")} {...(inDialog ? { "data-autofocus": true } : {})} />
    <ActionFeedback action={action} />
    <div className="flex flex-wrap gap-3">
      <button className={primaryButtonClass} disabled={action.pending || action.remaining > 0}>{inDialog ? "Сохранить" : "Переименовать проект"}</button>
      {inDialog ? <button type="button" className={buttonClass} onClick={onCancel}>Отмена</button> : null}
    </div>
  </form>;
}
