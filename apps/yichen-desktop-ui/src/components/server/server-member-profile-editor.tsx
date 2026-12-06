import { Save, X } from "lucide-react";
import { useId, useState } from "react";
import type {
  ServerMemberProfileSetRequest,
  ServerRegistrationFieldDefinition,
} from "../../../../../.tmp/yichen-contracts/index.js";
import type { ServerControlMember } from "../../platform/server-control-runtime.js";

export function ServerMemberProfileEditor({
  member,
  fields,
  busy,
  onSave,
  onClose,
}: Readonly<{
  member: ServerControlMember;
  fields: ReadonlyArray<ServerRegistrationFieldDefinition>;
  busy: boolean;
  onSave: (request: ServerMemberProfileSetRequest) => Promise<boolean>;
  onClose: () => void;
}>) {
  const formId = useId();
  const [name, setName] = useState(member.display_name);
  const [note, setNote] = useState(member.admin_note ?? "");
  const [answers, setAnswers] = useState<Record<string, string>>(() =>
    Object.fromEntries(
      (member.profile_answers ?? []).map((answer) => [
        answer.field_id,
        answer.value,
      ]),
    ),
  );
  const [failed, setFailed] = useState(false);
  const editableFields = fields.filter(
    (field) => field.field_id !== "user_nickname",
  );
  return (
    <div className="server-member-public-card-layer">
      <form
        className="server-member-profile-dialog"
        role="dialog"
        aria-modal="true"
        aria-label={`编辑${member.display_name}的成员资料`}
        onSubmit={(event) => {
          event.preventDefault();
          if (busy || !name.trim()) return;
          setFailed(false);
          void onSave({
            member_id: member.member_id,
            display_name: name.trim(),
            admin_note: note,
            answers: editableFields.map((field) => ({
              field_id: field.field_id,
              value: answers[field.field_id] ?? "",
            })),
          }).then((saved) => (saved ? onClose() : setFailed(true)));
        }}
      >
        <header>
          <h3>成员资料</h3>
        </header>
        <label>
          <span>昵称</span>
          <input
            value={name}
            maxLength={128}
            required
            disabled={busy}
            onChange={(event) => setName(event.currentTarget.value)}
          />
        </label>
        <label>
          <span>管理备注（仅管理端可见）</span>
          <textarea
            value={note}
            maxLength={2000}
            rows={3}
            disabled={busy}
            onChange={(event) => setNote(event.currentTarget.value)}
          />
        </label>
        {editableFields.map((field) => (
          <label key={field.field_id} htmlFor={`${formId}-${field.field_id}`}>
            <span>{field.title}</span>
            {field.input_kind === "long_text" ? (
              <textarea
                id={`${formId}-${field.field_id}`}
                value={answers[field.field_id] ?? ""}
                maxLength={2000}
                rows={3}
                disabled={busy}
                onChange={(event) =>
                  setAnswers({
                    ...answers,
                    [field.field_id]: event.currentTarget.value,
                  })
                }
              />
            ) : (
              <input
                id={`${formId}-${field.field_id}`}
                value={answers[field.field_id] ?? ""}
                maxLength={256}
                disabled={busy}
                onChange={(event) =>
                  setAnswers({
                    ...answers,
                    [field.field_id]: event.currentTarget.value,
                  })
                }
              />
            )}
          </label>
        ))}
        {failed ? <p role="alert">未能保存成员资料，请重试</p> : null}
        <footer>
          <button type="button" disabled={busy} onClick={onClose}>
            <X size={16} aria-hidden="true" />
            取消
          </button>
          <button type="submit" disabled={busy || !name.trim()}>
            <Save size={16} aria-hidden="true" />
            保存
          </button>
        </footer>
      </form>
    </div>
  );
}
