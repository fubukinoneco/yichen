import { BookOpenText, Library } from "lucide-react";
import { useState } from "react";

import {
  ProfileFieldTable,
  ProfileNumber,
  ProfileText,
} from "../index-workspace/profile-controls.js";
import { profileLimits } from "../index-workspace/profile-data.js";
import {
  FixedFramework,
  ProfileFrame,
} from "../index-workspace/profile-frame.js";
import type { useKnowledgeProfile } from "./profile.js";

const knowledgeStages = [
  [
    "learn",
    "从材料提取知识",
    "从材料提取知识 → 临时知识库",
    "提取知识的提示词",
    "learn_prompt",
    BookOpenText,
  ],
  [
    "internalize",
    "内化整理",
    "临时知识库 → 正式知识库",
    "内化整理提示词",
    "internalize_prompt",
    Library,
  ],
] as const;

export function KnowledgeSettingsPage({
  profile,
}: Readonly<{ profile: ReturnType<typeof useKnowledgeProfile> }>) {
  const [stage, setStage] = useState<(typeof knowledgeStages)[number]>(
    knowledgeStages[0],
  );
  const { value, busy, pending, readError, change } = profile;
  const disabled = busy !== null || pending !== null || readError !== null;
  const [phase, , , label, promptKey] = stage;
  return (
    <ProfileFrame domain="knowledge" state={profile} pending={pending !== null}>
      {value && (
        <>
          <section
            className="resource-index-profile__block"
            aria-label="任务参数"
          >
            <h3>任务参数</h3>
            <div className="resource-index-profile__parameters">
              <ProfileNumber
                label="每次读取字节数"
                value={value.read_window_bytes}
                min={profileLimits.readMin}
                max={profileLimits.readMax}
                note="仅用于从材料提取知识"
                disabled={disabled}
                onChange={(read_window_bytes) =>
                  change({ ...value, read_window_bytes })
                }
              />
              <ProfileNumber
                label="相关条目上限"
                value={value.related_limit}
                min={0}
                max={profileLimits.relatedMax}
                note="两阶段共用"
                disabled={disabled}
                onChange={(related_limit) =>
                  change({ ...value, related_limit })
                }
              />
            </div>
          </section>
          <FixedFramework domain="knowledge" />
          <section
            className="resource-index-profile__block"
            aria-label="阶段提示词"
          >
            <h3>阶段提示词</h3>
            <fieldset
              className="resource-index-profile__stages"
              aria-label="知识处理阶段"
            >
              {knowledgeStages.map((candidate) => {
                const [key, title, route, , , Icon] = candidate;
                return (
                  <button
                    key={key}
                    type="button"
                    aria-label={title}
                    aria-pressed={phase === key}
                    onClick={() => setStage(candidate)}
                  >
                    <span>
                      <Icon size={15} aria-hidden="true" />
                      {title}
                    </span>
                    <small>{route}</small>
                  </button>
                );
              })}
            </fieldset>
            <div className="resource-index-profile__prompt" key={phase}>
              <ProfileText
                label={label}
                value={value[promptKey]}
                limit={profileLimits.knowledgePrompt}
                rows={12}
                disabled={disabled}
                onChange={(text) => change({ ...value, [promptKey]: text })}
              />
            </div>
          </section>
          <ProfileFieldTable
            fields={value.fields}
            limit={profileLimits.knowledgeFields}
            shared
            managedHistory
            disabled={disabled}
            onChange={(fields) => change({ ...value, fields })}
          />
        </>
      )}
    </ProfileFrame>
  );
}
