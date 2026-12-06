import type { FormEvent } from "react";
import { useState } from "react";
import { FileUp, UnlockKeyhole } from "lucide-react";
import { native, type Snapshot } from "./native.js";

export function IdentityView({ snapshot, busy, run }: { snapshot: Snapshot; busy: boolean; run: (call: () => Promise<unknown>) => void }) {
  const [mode, setMode] = useState<"unlock" | "import">(snapshot.identities.length ? "unlock" : "import");
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    const form = event.currentTarget;
    const fields = new FormData(form);
    const passphrase = String(fields.get("passphrase") ?? "");
    form.reset();
    run(() => mode === "import"
      ? native.importIdentity(snapshot.scope_epoch, String(fields.get("account") ?? ""), passphrase, String(fields.get("device") ?? ""))
      : native.unlock(snapshot.scope_epoch, String(fields.get("person") ?? ""), passphrase));
  }
  return <main className="identity-view">
    <h1>身份</h1>
    <div className="tabs" role="tablist" aria-label="身份入口">
      <button type="button" role="tab" aria-selected={mode === "unlock"} disabled={busy || !snapshot.identities.length} onClick={() => setMode("unlock")}>已保存身份</button>
      <button type="button" role="tab" aria-selected={mode === "import"} disabled={busy} onClick={() => setMode("import")}>导入身份凭证</button>
    </div>
    <form onSubmit={submit} key={mode} className="field-stack">
      {mode === "unlock" ? <label>身份<select name="person" required disabled={busy}>
        {snapshot.identities.map((identity) => <option key={identity.person_id} value={identity.person_id}>{identity.display_name} · {identity.account_name}</option>)}
      </select></label> : <><label>身份账号<input name="account" required autoComplete="username" disabled={busy} maxLength={64} /></label>
        <label>设备名称<input name="device" required autoComplete="off" disabled={busy} maxLength={128} /></label></>}
      <label>身份密码<input name="passphrase" type="password" required autoComplete="current-password" disabled={busy} maxLength={1024} /></label>
      <button className="primary" disabled={busy} type="submit">{mode === "import" ? <FileUp size={16} /> : <UnlockKeyhole size={16} />}{busy ? "正在处理" : mode === "import" ? "选择并导入" : "解锁"}</button>
    </form>
  </main>;
}
