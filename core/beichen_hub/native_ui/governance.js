function responseText(response) {
  return response.items
    .map((item) => {
      if (item.kind === "text" || item.kind === "status") return item.text;
      if (item.kind === "error") return `[${item.code}] ${item.message}`;
      if (item.kind === "input_request" || item.kind === "confirmation_request")
        return item.prompt;
      if (item.kind === "attachment")
        return `[附件] ${item.attachment?.filename || item.attachment?.attachment_id || "未命名附件"}`;
      return `[${item.kind}]`;
    })
    .join("\\n");
}
async function loadGovernance() {
  if (!embedded || window.parent === window) {
    const title =
      {
        "xingshi-social-permissions": "权限组",
        "xingshi-social-members": "成员分组",
        "xingshi-social-admins": "核心管理员",
        "xingshi-social-governance": "提案与投票",
      }[v3View] || "身份与权限";
    app.innerHTML = `<div class="pageShell"><section class="settings-group" aria-label="${escapeHtml(title)}"><div class="settings-group-body"><div class="governanceWarning"><strong>需要易辰桌面</strong><div>请在已登录的易辰桌面中打开此页面。</div></div></div></section></div>`;
    mountV3PageFrame();
    return;
  }
  const permissionLabels = {
    "group.policy.manage": "管理权限组策略",
    "group.membership.assign": "调整人物权限组",
    "connector.manage": "管理外部渠道",
    "restricted_data.access": "访问受限数据",
    "automation.manage": "管理自动任务",
    "workspace.write": "写入工作区",
    "process.control": "控制进程",
    "external.publish": "对外发布",
    "thread.cross_control": "跨线程控制",
    "system.maintenance": "系统维护",
    "system.settings": "系统设置",
  };
  const permissions = Object.keys(permissionLabels);
  const proposalKindLabels = {
    add_external_core_admin: "新增核心管理员",
    remove_external_core_admin: "移除核心管理员",
    persona_update: "修改人格",
    work_mode_update: "修改工作状态",
  };
  const stateLabels = {
    pending: "待投票",
    approved: "已批准",
    rejected: "未通过",
    expired: "已到期",
    invalidated: "已失效",
    applying: "正在采用",
    applied: "已采用",
    apply_failed: "采用失败",
  };
  const tabDefinitions = [
    ["groups", "权限组"],
    ["members", "成员分组"],
    ["core", "核心管理员"],
    ["votes", "提案与投票"],
    ["instances", "实例状态"],
  ];
  const v3GovernanceTabs = {
    "xingshi-social-permissions": "groups",
    "xingshi-social-members": "members",
    "xingshi-social-admins": "core",
    "xingshi-social-governance": "votes",
  };
  const canonicalTab = v3GovernanceTabs[v3View];
  app.innerHTML = `<div class="governancePage"><header class="settings-page-actions">${refreshToolbarMarkup()}</header>
    ${canonicalTab ? "" : `<nav id="governanceTabs" class="governanceTabs" aria-label="身份与权限子页面">${tabDefinitions
      .map(
        ([key, label]) =>
          `<button data-tab="${key}" type="button" aria-selected="false">${label}</button>`,
      )
      .join("")}</nav>`}
    <section id="governanceBody" class="governanceBody" aria-live="polite"></section></div>`;
  const body = byId("governanceBody");
  const draftValues = new Map();
  let submitting = 0;
  const fieldValue = control => control.type === "checkbox" ? control.checked : control.value;
  const trackDraft = (selector, host = body) => {
    for (const control of draftValues.keys()) if (!control.isConnected) draftValues.delete(control);
    for (const control of host.querySelectorAll(selector)) draftValues.set(control, fieldValue(control));
  };
  const hasDraft = () => [...draftValues].some(([control, initial]) => control.isConnected && fieldValue(control) !== initial);
  const submit = (work) => async (...args) => {
    submitting++;
    try { return await work(...args); }
    finally { submitting--; }
  };
  if (typeof registerSettingsHostLeaveGuard === "function")
    registerSettingsHostLeaveGuard(() => submitting ? { kind: "block", message: "正在提交并核对治理操作。" }
      : hasDraft() ? { kind: "confirm", message: "治理页面仍有未保存的输入。" } : null);
  const groupPage = { page: 1, pageSize: DEFAULT_PAGE_SIZE },
    corePage = { page: 1, pageSize: DEFAULT_PAGE_SIZE },
    votePage = { page: 1, pageSize: DEFAULT_PAGE_SIZE };
  let activeTab =
    canonicalTab ||
    new URLSearchParams(location.search).get("tab") ||
    "groups";
  if (!tabDefinitions.some(([key]) => key === activeTab)) activeTab = "groups";
  const hostRequest = (action, payload = {}) =>
    beichenGovernanceHostRequest(action, payload);
  const pointer = new URLSearchParams(location.search).get("proposal_id");
  const proposalPointer = /^GVP_[0-9a-f]{64}$/.test(pointer || "") ? pointer : null;
  const renderError = (error) => {
    body.innerHTML = `<div class="governanceWarning"><strong>当前治理数据不可用</strong><div>${escapeHtml(error.message || String(error))}</div></div>`;
  };
  const governanceRevision = (records) =>
    Math.max(
      0,
      ...records.map((item) => Number(item.governance_revision || 0)),
    );
  const permissionInputs = (selected, disabled = false) =>
    `<div class="permissionGrid">${permissions
      .map(
        (permission) =>
          `<label><input type="checkbox" data-permission="${permission}" ${selected.includes(permission) ? "checked" : ""} ${disabled ? "disabled" : ""}><span>${escapeHtml(permissionLabels[permission])}</span></label>`,
      )
      .join("")}</div>`;
  const readPermissions = (host) =>
    [...host.querySelectorAll("input[data-permission]:checked")].map(
      (item) => item.dataset.permission,
    );
  const refreshGroups = async () => {
    const result = await hostRequest("group_list", {
      limit: groupPage.pageSize,
      offset: (groupPage.page - 1) * groupPage.pageSize,
    });
    if (
      !result ||
      !Array.isArray(result.records) ||
      !Number.isSafeInteger(result.total)
    )
      throw new Error("beichen.governance.invalid_group_list");
    const groups = result.records;
    const currentGovernanceRevision = governanceRevision(groups);
    body.innerHTML = `<div class="governanceList"><section class="settings-group"><header class="settings-group-head"><div><h3>分组目录</h3>
      <p>分组说明只供北辰中枢参考，不会授予权限。下方勾选项只控制需要明确授权的操作。</p></div></header>
      <div id="governanceGroupList" class="governanceList">${groups
        .map((group) => {
          const fixed =
            group.builtin_kind === "core_admin" ||
            group.builtin_kind === "stranger";
          return `<article class="governanceGroup" data-group-id="${escapeHtml(group.group_id)}" data-group-revision="${escapeHtml(group.group_revision)}" data-governance-revision="${escapeHtml(group.governance_revision)}">
          <header><div><h3>${escapeHtml(group.display_name)}</h3><div class="governanceGroupMeta">${escapeHtml(group.group_id)} · revision ${escapeHtml(group.group_revision)}</div></div>
          ${group.builtin_kind ? `<span class="statusPill">内建分组</span>` : '<button class="danger deleteGroup" type="button">删除</button>'}</header>
          <label class="settings-field"><span>分组名称</span><input class="groupName" maxlength="80" value="${escapeHtml(group.display_name)}" ${fixed ? "disabled" : ""}></label>
          <label class="settings-field"><span>给北辰中枢的分组提示</span><textarea class="groupDescription" maxlength="2000" ${fixed ? "disabled" : ""}>${escapeHtml(group.soft_prompt_description || "")}</textarea></label>
          ${permissionInputs(Array.isArray(group.hard_permissions) ? group.hard_permissions : [], fixed)}
          <div class="governanceActions settings-actions">${fixed ? '<span class="muted">此内建组的硬权限固定。</span>' : '<button class="saveGroup" type="button">保存分组</button>'}<span class="governanceStatus settings-status"></span></div></article>`;
        })
        .join("")}</div></section>
      <section class="settings-group"><header class="settings-group-head"><div><h3>新建权限组</h3><p>新组使用不可猜测的固定 ID，初始权限由当前勾选项决定。</p></div></header>
        <label class="settings-field"><span>名称</span><input id="newGroupName" maxlength="80"></label>
        <label class="settings-field"><span>给北辰中枢的分组提示</span><textarea id="newGroupDescription" maxlength="2000"></textarea></label>
        <div id="newGroupPermissions">${permissionInputs([])}</div>
        <div class="governanceActions settings-actions"><button id="createGroup" type="button">新建分组</button><span id="createGroupState" class="governanceStatus settings-status"></span></div></section></div>`;
    const groupPager = document.createElement("div");
    groupPager.id = "governanceGroupPager";
    byId("governanceGroupList").after(groupPager);
    renderPager(
      groupPager,
      groupPage,
      result.total,
      (next) => {
        Object.assign(groupPage, next);
        return refreshGroups();
      },
      { label: "权限组" },
    );
    trackDraft(".groupName, .groupDescription, #newGroupName, #newGroupDescription, input[data-permission]");
    byId("governanceGroupList").onclick = submit(async (event) => {
      const row = event.target.closest(".governanceGroup");
      if (!row) return;
      const state = row.querySelector(".governanceStatus");
      if (event.target.closest(".saveGroup")) {
        const button = event.target.closest(".saveGroup");
        try {
          const { password } = await requestProtectedSave("保存权限组");
          button.disabled = true;
          state.textContent = "正在保存...";
          const response = await hostRequest("group_update", {
            group_id: row.dataset.groupId,
            display_name: row.querySelector(".groupName").value.trim(),
            soft_prompt_description:
              row.querySelector(".groupDescription").value,
            hard_permissions: readPermissions(row),
            expected_group_revision: Number(row.dataset.groupRevision),
            expected_governance_revision: Number(
              row.dataset.governanceRevision,
            ),
            password,
          });
          const saved = response.result || response;
          if (saved.group_id !== row.dataset.groupId)
            throw new Error("保存回执与权限组不匹配");
          const refreshed = await refreshGroups(),
            actual = refreshed.records.find(
              (item) => item.group_id === saved.group_id,
            );
          if (
            !actual ||
            actual.display_name !== saved.display_name ||
            Number(actual.group_revision) !== Number(saved.group_revision)
          )
            throw new Error("保存校验失败：权限组未按回执回读");
        } catch (error) {
          state.textContent = error.message;
        } finally {
          if (button.isConnected) button.disabled = false;
        }
      }
      if (event.target.closest(".deleteGroup")) {
        if (!confirm("删除后，该组成员会自动迁入陌生人组。确认删除？")) return;
        const button = event.target.closest(".deleteGroup");
        try {
          const { password } = await requestProtectedSave("删除权限组");
          button.disabled = true;
          state.textContent = "正在删除...";
          const response = await hostRequest("group_delete", {
            group_id: row.dataset.groupId,
            expected_group_revision: Number(row.dataset.groupRevision),
            expected_governance_revision: Number(
              row.dataset.governanceRevision,
            ),
            password,
          });
          const saved = response.result || response;
          if (saved.group_id !== row.dataset.groupId || saved.deleted !== true)
            throw new Error("删除回执与权限组不匹配");
          groupPage.page = 1;
          await refreshGroups();
        } catch (error) {
          state.textContent = error.message;
        } finally {
          if (button.isConnected) button.disabled = false;
        }
      }
    });
    byId("createGroup").onclick = submit(async () => {
      const button = byId("createGroup"),
        state = byId("createGroupState");
      try {
        const { password } = await requestProtectedSave("新建权限组");
        button.disabled = true;
        state.textContent = "正在新建...";
        const response = await hostRequest("group_create", {
          display_name: byId("newGroupName").value.trim(),
          soft_prompt_description: byId("newGroupDescription").value,
          hard_permissions: readPermissions(byId("newGroupPermissions")),
          expected_governance_revision: currentGovernanceRevision,
          password,
        });
        const saved = response.result || response;
        if (!saved.group_id) throw new Error("新建回执缺少权限组 ID");
        groupPage.page = 1;
        const refreshed = await refreshGroups();
        if (!refreshed.records.some((item) => item.group_id === saved.group_id))
          throw new Error("保存校验失败：新权限组未在权威列表回读");
      } catch (error) {
        state.textContent = error.message;
      } finally {
        if (button.isConnected) button.disabled = false;
      }
    });
    return result;
  };
  const memberPage = { page: 1, pageSize: DEFAULT_PAGE_SIZE };
  const refreshMembers = async () => {
    const [groupResult, result] = await Promise.all([
      hostRequest("group_list", { limit: 100, offset: 0 }),
      xingshiFormalHostRequest("business_query", {
        dataset: "relationship_records",
        query_text: null,
        limit: memberPage.pageSize,
        offset: (memberPage.page - 1) * memberPage.pageSize,
        max_output_bytes: 40000,
      }),
    ]);
    if (
      !groupResult ||
      !Array.isArray(groupResult.records) ||
      !result ||
      !Array.isArray(result.records) ||
      !Number.isSafeInteger(result.total)
    )
      throw new Error("beichen.governance.invalid_member_projection");
    const groups = groupResult.records;
    const currentGovernanceRevision = governanceRevision(groups);
    body.innerHTML = `<section class="settings-group"><header class="settings-group-head"><div><h3>权限组归属</h3><p>人物权限组与组织成员关系分别维护；本页只修改权限组归属。</p></div></header><div class="settings-table-scroll"><table class="v3Table"><thead><tr><th>人物</th><th>当前权限组</th><th>目标权限组</th><th>关系版本</th><th></th></tr></thead><tbody>${result.records.map((record) => `<tr data-person-id="${escapeHtml(record.person_id || "")}" data-relationship-revision="${escapeHtml(record.revision || 0)}"><td><strong>${escapeHtml(record.person_id || "-")}</strong><div class="mini">${escapeHtml(record.record_id || "")}</div></td><td>${escapeHtml(record.permission_group_id || "-")}</td><td><select data-target-group>${groups.map((group) => `<option value="${escapeHtml(group.group_id)}" ${group.group_id === record.permission_group_id ? "selected" : ""}>${escapeHtml(group.display_name)}</option>`).join("")}</select></td><td>${escapeHtml(record.revision || "-")}</td><td><button data-member-save>保存</button><div class="status" data-member-state></div></td></tr>`).join("") || '<tr><td colspan="5">当前页没有人物记录。</td></tr>'}</tbody></table></div><div id="memberPager"></div></section>`;
    trackDraft("[data-target-group]");
    body.querySelectorAll("[data-member-save]").forEach(
      (button) =>
        (button.onclick = submit(async () => {
          const row = button.closest("tr"),
            state = row.querySelector("[data-member-state]");
          try {
            const { password } = await requestProtectedSave("保存成员分组");
            button.disabled = true;
            state.textContent = "正在保存并回读...";
            const response = await hostRequest("person_group_assign", {
              target_person_id: row.dataset.personId,
              target_group_id: row.querySelector("[data-target-group]").value,
              expected_relationship_revision: Number(
                row.dataset.relationshipRevision,
              ),
              expected_governance_revision: currentGovernanceRevision,
              password,
            });
            const saved = response.result || response;
            if (
              saved.target_person_id !== row.dataset.personId ||
              saved.target_group_id !==
                row.querySelector("[data-target-group]").value
            )
              throw new Error("保存回执与成员分组不匹配");
            const refreshed = await refreshMembers(),
              actual = refreshed.records.find(
                (item) => item.person_id === saved.target_person_id,
              );
            if (!actual || actual.permission_group_id !== saved.target_group_id)
              throw new Error("保存校验失败：成员分组未按回执回读");
          } catch (error) {
            if (error.message !== "save_cancelled")
              state.textContent = error.message || String(error);
          } finally {
            if (button.isConnected) button.disabled = false;
          }
        })),
    );
    renderPager(
      byId("memberPager"),
      memberPage,
      result.total,
      (next) => {
        Object.assign(memberPage, next);
        return refreshMembers();
      },
      { label: "人物" },
    );
    return result;
  };
  const refreshCore = async () => {
    const result = await hostRequest("core_list", {
      limit: corePage.pageSize,
      offset: (corePage.page - 1) * corePage.pageSize,
    });
    if (
      !result ||
      !Array.isArray(result.records) ||
      !Number.isSafeInteger(result.total)
    )
      throw new Error("beichen.governance.invalid_core_list");
    const records = result.records;
    const toolApproval = await hostRequest("tool_approval_settings", {});
    if (typeof toolApproval?.enabled !== "boolean")
      throw new Error("beichen.governance.invalid_tool_approval_settings");
    body.innerHTML = `<div class="governanceList"><section class="settings-group"><header class="settings-group-head"><div><h3>管理员资格</h3><p>管理员资格与普通权限组分开设置。管理员的凭据被锁定后，这位管理员仍计入投票总人数。</p></div></header>
      <div class="settings-table-scroll"><table><thead><tr><th>人物</th><th>资格</th><th>凭据</th><th>revision</th></tr></thead><tbody>${
        records
          .map(
            (record) =>
              `<tr><td>${escapeHtml(record.person_id)}</td><td>${escapeHtml(record.status)}</td><td>${escapeHtml(record.credential_state)}</td><td>${escapeHtml(record.record_revision)}</td></tr>`,
          )
          .join("") || '<tr><td colspan="4">尚未建立核心管理员。</td></tr>'
      }</tbody></table></div></section>
      <section class="settings-group"><header class="settings-group-head"><div><h3>为新管理员登记凭据</h3><p>如果新增该人物的提案已全票通过，这里会完成该提案；否则由本套易辰的根管理员验证密码后直接指定，不等待投票。目标人物必须已经登记在人物与关系中。</p><p>这里要求的是本套易辰的根管理员，不是 Windows 管理员或任意核心管理员。</p></div></header>
        <div class="governanceCredentialForm"><label class="settings-field"><span>根管理员的人物 ID</span><input id="rootAddVoterPid" placeholder="PID_..."></label>
        <label class="settings-field"><span>根管理员的易辰登录密码</span><input id="rootAddPassword" type="password" autocomplete="current-password"></label>
        <label class="settings-field"><span>目标人物 ID</span><input id="rootAddTargetPid" placeholder="PID_..."></label>
        <label class="settings-field"><span>目标管理员密码</span><input id="rootAddTargetPassword" type="password" autocomplete="new-password"></label>
        <label class="settings-field"><span>指定理由</span><textarea id="rootAddReason" maxlength="2000"></textarea></label></div>
        <div class="governanceActions settings-actions"><button id="rootForceAdd" type="button">登记并完成</button><span id="rootForceAddState" class="governanceStatus settings-status"></span></div></section>
      <section class="settings-group"><header class="settings-group-head"><div><h3>工具自动批准</h3></div></header>
        <label><input id="toolAutoApprove" type="checkbox" ${toolApproval.enabled ? "checked" : ""}>自动批准工具执行</label>
        <div class="governanceActions settings-actions"><button id="saveToolAutoApprove" type="button">保存工具审批设置</button><span id="toolAutoApproveState" class="governanceStatus settings-status"></span></div></section></div>`;
    trackDraft("#rootAddVoterPid, #rootAddPassword, #rootAddTargetPid, #rootAddTargetPassword, #rootAddReason, #toolAutoApprove");
    byId("saveToolAutoApprove").onclick = submit(async () => {
      const button = byId("saveToolAutoApprove"), input = byId("toolAutoApprove"), state = byId("toolAutoApproveState");
      let submitted = false, applied = false;
      try {
        button.disabled = true;
        input.disabled = true;
        const enabled = input.checked;
        const authorization = await requestProtectedSave("保存工具自动批准设置", {
          includeActor: true,
          warning: enabled
            ? "请使用已登录的本套易辰根管理员身份验证密码。开启后，符合条件的本机非沙盒命令申请也无需逐次确认，并按当前 Windows 用户的权限执行。易辰的身份和工具授权仍然有效；仍需回答业务确认和补充信息。"
            : "请使用已登录的本套易辰根管理员身份验证密码。关闭后，非沙盒命令申请必须由本人逐次确认。",
        });
        state.textContent = "正在验证并保存工具审批设置...";
        submitted = true;
        await hostRequest("root_set_tool_auto_approve", {
          voter_person_id: authorization.actorPersonId,
          password: authorization.password,
          enabled,
          reason: authorization.reason,
        });
        applied = true;
        const current = await hostRequest("tool_approval_settings", {});
        if (current?.enabled !== enabled) throw new Error("工具审批设置回读不一致");
        draftValues.set(input, current.enabled);
        state.textContent = enabled ? "工具自动批准已开启" : "工具自动批准已关闭";
      } catch (error) {
        const detail = error.message || String(error);
        state.textContent = (applied ? "已提交，但未能重新读取验证。请先刷新核对，当前选择已保留：" : submitted ? "还不能确认是否已保存。请先刷新核对，当前选择已保留：" : "未提交，当前选择已保留：") + detail;
      } finally {
        if (button.isConnected) button.disabled = false;
        if (input.isConnected) input.disabled = false;
      }
    });
    const corePager = document.createElement("div");
    corePager.id = "governanceCorePager";
    body.querySelector(".settings-table-scroll").after(corePager);
    renderPager(
      corePager,
      corePage,
      result.total,
      (next) => {
        Object.assign(corePage, next);
        return refreshCore();
      },
      { label: "核心管理员" },
    );
    byId("rootForceAdd").onclick = submit(async () => {
      const button = byId("rootForceAdd"),
        password = byId("rootAddPassword"),
        targetPassword = byId("rootAddTargetPassword"),
        state = byId("rootForceAddState");
      try {
        button.disabled = true;
        state.textContent = "正在验证并指定...";
        await hostRequest("root_force_add_core_admin", {
          voter_person_id: byId("rootAddVoterPid").value.trim(),
          password: password.value,
          target_person_id: byId("rootAddTargetPid").value.trim(),
          target_password: targetPassword.value,
          reason: byId("rootAddReason").value.trim(),
        });
        state.textContent = "核心管理员已指定";
        await refreshCore();
      } catch (error) {
        state.textContent = error.message || String(error);
      } finally {
        password.value = "";
        targetPassword.value = "";
        if (button.isConnected) button.disabled = false;
      }
    });
  };
  const refreshVotes = async () => {
    const [result, hubSettings] = await Promise.all([
      hostRequest("proposal_list", {
        limit: votePage.pageSize,
        offset: (votePage.page - 1) * votePage.pageSize,
      }),
      api("/api/hub/settings"),
    ]);
    if (
      !result ||
      !Array.isArray(result.records) ||
      !Number.isSafeInteger(result.total)
    )
      throw new Error("beichen.governance.invalid_proposal_list");
    const proposals = [...result.records];
    if (proposalPointer && !proposals.some(proposal => proposal.proposal_id === proposalPointer)) {
      // The URL selects a record, not an authority. The original host owner
      // still checks the current identity before returning any proposal.
      const selected = await hostRequest("proposal_get", { proposal_id: proposalPointer });
      const original = selected?.proposal || selected;
      if (original?.proposal_id !== proposalPointer) throw new Error("beichen.governance.invalid_proposal_list");
      proposals.unshift(original);
    }
    const workModes = Array.isArray(hubSettings?.persona?.work_modes)
      ? hubSettings.persona.work_modes
      : [];
    body.innerHTML = `<div class="governanceList"><section class="settings-group"><header class="settings-group-head"><div><h3>提案与投票</h3><p>发起后，投票人和一周的期限不再变更。满足通过条件后，系统将直接采纳提交时的内容。</p></div></header>
      <div id="proposalList" class="governanceList">${
        proposals
          .map(
            (
              proposal,
            ) => `<article class="governanceGroup" data-proposal-id="${escapeHtml(proposal.proposal_id)}">
        <div class="governanceProposalSummary"><strong>${escapeHtml(proposalKindLabels[proposal.kind] || proposal.kind)}</strong>
        <span>${escapeHtml(stateLabels[proposal.state] || proposal.state)}</span><span>${escapeHtml((proposal.votes || []).length)} / ${escapeHtml((proposal.voters || []).length)} 已投票</span>
        <button class="secondary proposalDetail" type="button">查看</button></div><div class="governanceDetail hidden"></div></article>`,
          )
          .join("") || '<div class="settings-empty">当前没有治理投票。</div>'
      }</div></section>
      <section class="settings-group"><header class="settings-group-head"><div><h3>发起提案</h3><p>这里只提供新增管理员、移除管理员、修改人格和修改工作状态四种固定流程。</p></div></header>
        <div class="settings-field-grid"><label class="settings-field"><span>提案类型</span><select id="proposalKind">${Object.entries(
          proposalKindLabels,
        )
          .map(([value, label]) => `<option value="${value}">${label}</option>`)
          .join("")}</select></label>
        <label class="settings-field"><span>发起理由</span><textarea id="proposalReason" maxlength="2000"></textarea></label>
        <label id="proposalTargetPersonField" class="settings-field"><span>目标人物 ID</span><input id="proposalTargetPerson" placeholder="PID_..."></label>
        <label id="proposalPersonalityField" class="settings-field"><span>完整人格提示词</span><textarea id="proposalPersonality"></textarea></label>
        <div id="proposalWorkModeField"><label class="settings-field"><span>工作状态</span><select id="proposalWorkModeId">${workModes.map((mode) => `<option value="${escapeHtml(mode.mode_id)}">${escapeHtml(mode.mode_id)} · ${escapeHtml(mode.title)}</option>`).join("")}</select></label>
        <label class="settings-field"><span>修改后的工作状态提示词</span><textarea id="proposalWorkModePrompt"></textarea></label></div></div>
        <div class="governanceActions settings-actions"><button id="createProposal" type="button">发起提案</button><span id="createProposalState" class="governanceStatus settings-status"></span></div></section></div>`;
    const votePager = document.createElement("div");
    votePager.id = "governanceVotePager";
    byId("proposalList").after(votePager);
    renderPager(
      votePager,
      votePage,
      result.total,
      (next) => {
        Object.assign(votePage, next);
        return refreshVotes();
      },
      { label: "提案与投票" },
    );
    const kind = byId("proposalKind"),
      updateProposalFields = () => {
        const value = kind.value;
        byId("proposalTargetPersonField").classList.toggle(
          "hidden",
          !["add_external_core_admin", "remove_external_core_admin"].includes(
            value,
          ),
        );
        byId("proposalPersonalityField").classList.toggle(
          "hidden",
          value !== "persona_update",
        );
        byId("proposalWorkModeField").classList.toggle(
          "hidden",
          value !== "work_mode_update",
        );
      };
    kind.onchange = updateProposalFields;
    updateProposalFields();
    const syncWorkModePrompt = () => {
      const selected = workModes.find(
        (mode) => String(mode.mode_id) === byId("proposalWorkModeId").value,
      );
      byId("proposalWorkModePrompt").value = selected
        ? String(selected.prompt || "")
        : "";
    };
    byId("proposalWorkModeId").onchange = syncWorkModePrompt;
    syncWorkModePrompt();
    trackDraft("#proposalKind, #proposalReason, #proposalTargetPerson, #proposalPersonality, #proposalWorkModeId, #proposalWorkModePrompt");
    byId("proposalList").onclick = async (event) => {
      const button = event.target.closest(".proposalDetail");
      if (!button) return;
      const row = button.closest("[data-proposal-id]"),
        detail = row.querySelector(".governanceDetail");
      if (!detail.classList.contains("hidden")) {
        detail.classList.add("hidden");
        return;
      }
      try {
        button.disabled = true;
        const proposalResult = await hostRequest("proposal_get", {
          proposal_id: row.dataset.proposalId,
        });
        const proposal =
          proposalResult && proposalResult.proposal
            ? proposalResult.proposal
            : proposalResult;
        const candidate =
          proposalResult?.candidate_content?.schema_version === "migration-static-v1"
            ? proposalResult.candidate_content
            : proposalResult &&
          Object.prototype.hasOwnProperty.call(
            proposalResult,
            "requested_change",
          )
            ? proposalResult.requested_change
            : proposalResult &&
                Object.prototype.hasOwnProperty.call(
                  proposalResult,
                  "candidate_content",
                )
              ? proposalResult.candidate_content
              : proposal.candidate_content;
        const candidateText =
          candidate === undefined || candidate === null
            ? ""
            : proposal.kind === "persona_update" &&
                candidate.schema_version !== "migration-static-v1" &&
                typeof candidate.personality === "string"
              ? candidate.personality
              : proposal.kind === "work_mode_update" &&
                  candidate.work_mode_id !== undefined
                ? `工作状态 ${candidate.work_mode_id}${candidate.work_mode_title ? " · " + candidate.work_mode_title : ""}\n${candidate.work_mode_prompt || ""}`
                : typeof candidate === "string"
                  ? candidate
                  : JSON.stringify(candidate, null, 2);
        const voteBy = new Map(
          (proposal.votes || []).map((vote) => [
            vote.principal_kind + ":" + vote.principal_id,
            vote,
          ]),
        );
        detail.innerHTML = `<div class="governanceFacts"><div class="governanceFact"><span>提案 ID</span><strong>${escapeHtml(proposal.proposal_id)}</strong></div>
          <div class="governanceFact"><span>发起理由</span><strong>${escapeHtml(proposal.reason || "-")}</strong></div>
          <div class="governanceFact"><span>目标人物</span><strong>${escapeHtml(proposal.target_person_id || "-")}</strong></div>
          <div class="governanceFact"><span>规则</span><strong>${escapeHtml(proposal.vote_rule)} · 需要 ${escapeHtml(proposal.required_approvals ?? "-")} 票</strong></div>
          <div class="governanceFact"><span>截止时间</span><strong>${escapeHtml(new Date(proposal.deadline_at_unix_ms).toLocaleString())}</strong></div></div>
          ${candidateText === "" ? "" : `<div class="settings-group"><header class="settings-group-head"><div><h3>提交内容</h3></div></header><pre>${escapeHtml(candidateText)}</pre></div>`}
          <div class="settings-table-scroll"><table><thead><tr><th>投票人</th><th>状态</th></tr></thead><tbody>${(
            proposal.voters || []
          )
            .map((voter) => {
              const vote = voteBy.get(
                voter.principal_kind + ":" + voter.principal_id,
              );
              return `<tr><td>${escapeHtml(voter.principal_id)}</td><td>${escapeHtml(vote ? vote.decision : "待投票")}</td></tr>`;
            })
            .join("")}</tbody></table></div>
          <div class="governanceCredentialForm"><label class="settings-field"><span>我的人物 ID</span><input class="votePid" placeholder="PID_..."></label>
          <label class="settings-field"><span>密码</span><input class="votePassword" type="password" autocomplete="current-password"></label>
          <div class="governanceActions settings-actions"><button class="voteYes" type="button">赞成</button><button class="voteNo secondary" type="button">反对</button></div></div>
          <div class="governanceActions settings-actions">${proposal.state === "pending" && ["persona_update", "work_mode_update"].includes(proposal.kind) ? '<button class="proposalOverride" type="button">验证密码并直接采纳提案</button><small>有权限的管理员可直接采纳，无需等待常规投票。请在提交后查看应用结果。</small>' : ""}<span class="governanceStatus settings-status"></span></div>`;
        trackDraft(".votePid, .votePassword", detail);
        const castVote = submit(async (decision) => {
          const password = detail.querySelector(".votePassword"),
            state = detail.querySelector(".governanceStatus");
          try {
            state.textContent = "正在投票...";
            await hostRequest("credential_vote", {
              voter_person_id: detail.querySelector(".votePid").value.trim(),
              password: password.value,
              proposal_id: proposal.proposal_id,
              proposal_hash: proposal.candidate_sha256,
              decision,
            });
            state.textContent = "投票已登记";
            await refreshVotes();
          } catch (error) {
            state.textContent = error.message;
          } finally {
            password.value = "";
          }
        });
        detail.querySelector(".voteYes").onclick = () => castVote("yes");
        detail.querySelector(".voteNo").onclick = () => castVote("no");
        const override = detail.querySelector(".proposalOverride");
        if (override)
          override.onclick = submit(async () => {
            const password = detail.querySelector(".votePassword"),
              state = detail.querySelector(".governanceStatus");
            try {
              override.disabled = true;
              state.textContent = "正在验证密码并直接采纳提案…";
              await hostRequest("credential_override_adopt", {
                voter_person_id: detail.querySelector(".votePid").value.trim(),
                password: password.value,
                proposal_id: proposal.proposal_id,
              });
              await refreshVotes();
            } catch (error) {
              state.textContent = error.message || String(error);
            } finally {
              password.value = "";
              override.disabled = false;
            }
          });
        detail.classList.remove("hidden");
      } catch (error) {
        detail.textContent = error.message;
        detail.classList.remove("hidden");
      } finally {
        button.disabled = false;
      }
    };
    byId("createProposal").onclick = submit(async () => {
      const button = byId("createProposal"),
        state = byId("createProposalState"),
        value = kind.value;
      try {
        button.disabled = true;
        state.textContent = "正在创建...";
        await hostRequest("proposal_create", {
          kind: value,
          reason: byId("proposalReason").value.trim(),
          target_person_id: [
            "add_external_core_admin",
            "remove_external_core_admin",
          ].includes(value)
            ? byId("proposalTargetPerson").value.trim()
            : null,
          personality:
            value === "persona_update"
              ? byId("proposalPersonality").value
              : null,
          work_mode_id:
            value === "work_mode_update"
              ? Number(byId("proposalWorkModeId").value)
              : null,
          work_mode_prompt:
            value === "work_mode_update"
              ? byId("proposalWorkModePrompt").value
              : null,
        });
        await refreshVotes();
      } catch (error) {
        state.textContent = error.message;
      } finally {
        if (button.isConnected) button.disabled = false;
      }
    });
    if (proposalPointer) {
      const selected = [...byId("proposalList").querySelectorAll("[data-proposal-id]")]
        .find(row => row.dataset.proposalId === proposalPointer);
      if (selected) await byId("proposalList").onclick({ target: selected.querySelector(".proposalDetail") });
    }
  };
  const refreshInstances = async () => {
    const [health, onebot] = await Promise.all([
      api("/api/health"),
      api("/api/onebot/settings"),
    ]);
    const frontend = health.frontend || {},
      hub = health.hub || {},
      server = onebot.onebot_server || {};
    body.innerHTML = `<div class="governanceList"><section class="settings-group"><header class="settings-group-head"><div><h3>渠道实例状态</h3><p>这里只显示各渠道报告的运行状态。请到对应渠道页面启动或停止服务。</p></div></header>
      <div class="governanceInstanceGrid"><article class="governanceInstance"><h3>北辰中枢（AI）管理页面</h3><strong>${escapeHtml(frontend.status || "暂未收到状态")}</strong><span>${escapeHtml(frontend.url || "")}</span></article>
      <article class="governanceInstance"><h3>北辰中枢（AI）运行状态</h3><strong>${hub.accepting_events ? "接收中" : "未接收"}</strong><span>${escapeHtml(hub.status || hub.runtime_status || "")}</span></article>
      <article class="governanceInstance"><h3>QQ / OneBot</h3><strong>${escapeHtml(server.status || "暂未收到状态")}</strong><span>${escapeHtml(server.endpoint || server.url || "")}</span></article></div>
      <div class="governanceActions settings-actions"><a href="/napcat">QQ 配置</a><a href="/onebot">易辰原生框架对话设置</a><a href="/channels">模型设置（星核熔炉）</a></div></section></div>`;
  };
  const loaders = {
    groups: refreshGroups,
    members: refreshMembers,
    core: refreshCore,
    votes: refreshVotes,
    instances: refreshInstances,
  };
  const activate = async (tab) => {
    activeTab = tab;
    document
      .querySelectorAll("#governanceTabs button")
      .forEach((button) =>
        button.setAttribute(
          "aria-selected",
          String(button.dataset.tab === tab),
        ),
      );
    body.innerHTML = '<div class="status">正在读取...</div>';
    try {
      await loaders[tab]();
    } catch (error) {
      renderError(error);
    }
  };
  const tabs = byId("governanceTabs");
  if (tabs) tabs.onclick = (event) => {
    const button = event.target.closest("button[data-tab]");
    if (button) activate(button.dataset.tab);
  };
  createRefreshController({ refresh: () => activate(activeTab) }).bind(app);
  await activate(activeTab);
}
