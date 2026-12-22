import { CircleHelp, Send } from "lucide-react";
import { useId, useLayoutEffect, useRef, useState } from "react";
import type { InteractiveQuestionOptionId } from "../../platform/interactive-conversation-runtime.js";
import type { ApprovalDisplayLanguage } from "./interactive-approval-card.js";
import { interactiveMessageTextError } from "./interactive-message-input.js";
import type { InteractiveQuestionRow } from "./interactive-transcript.js";

export type InteractiveQuestionAnswer = Readonly<{ optionId: InteractiveQuestionOptionId } | { text: string }>;
export type InteractiveQuestionDraft = Readonly<{ choice: InteractiveQuestionOptionId | "custom" | null; text: string }>;
const emptyAnswer: InteractiveQuestionDraft = { choice: null, text: "" };

export function InteractiveQuestionCard({ row, current, answered, answeredByBeichen = false, allowed, onAnswer, language = "zh",
  draft = emptyAnswer, onEdit, promptAlreadyVisible }: Readonly<{
  row: InteractiveQuestionRow;
  current: boolean;
  answered: boolean;
  answeredByBeichen?: boolean;
  allowed: boolean;
  onAnswer: (answer: InteractiveQuestionAnswer) => void;
  language?: ApprovalDisplayLanguage;
  draft?: InteractiveQuestionDraft;
  onEdit?: (draft: InteractiveQuestionDraft) => void;
  promptAlreadyVisible?: boolean;
}>) {
  const id = useId();
  const [localDraft, setLocalDraft] = useState(draft);
  const edit = onEdit ?? setLocalDraft;
  const { choice, text } = onEdit === undefined ? localDraft : draft;
  const { prompt, options } = row.question;
  const t = (zh: string, en: string) => language === "zh" ? zh : en;
  const canSelect = current && !answered;
  const custom = choice === "custom";
  const revealAnswer = useRef(false);
  const submit = useRef<HTMLButtonElement>(null);
  useLayoutEffect(() => {
    // Only follow an explicit expansion, never a restored draft or history refresh.
    if (revealAnswer.current && custom && canSelect) {
      submit.current?.scrollIntoView?.({ block: "nearest", inline: "nearest" });
    }
    revealAnswer.current = false;
  }, [custom, canSelect]);
  const answer = text.trim();
  const textError = custom ? interactiveMessageTextError(answer) : null;
  const formReady = allowed && choice !== null &&
    (custom ? answer !== "" && textError === null : options.some((option) => option.option_id === choice));
  const heading = t("补充信息", "Clarification");
  const other = t("其他（自行填写）", "Other (write your answer)");
  return <section className="interactive-question" aria-labelledby={`${id}-title`} lang={language}
    data-interactive-record={row.key} tabIndex={-1}>
    <div className="interactive-question__heading">
      <CircleHelp size={15} aria-hidden="true" /><strong id={`${id}-title`}>{heading}</strong>
      {canSelect ? null : <small>{answered
        ? (answeredByBeichen ? t("北辰中枢（AI）代答", "Answered by Beichen") : t("已回答", "Answered"))
        : t("已不再接收回答", "No longer accepting answers")}</small>}
    </div>
    {promptAlreadyVisible ? null : <p className="interactive-question__prompt"><bdi>{prompt}</bdi></p>}
    {canSelect ? <form onSubmit={(event) => {
      event.preventDefault();
      if (!formReady) return;
      if (choice === "custom") onAnswer({ text: answer });
      else if (choice !== null) onAnswer({ optionId: choice });
    }}>
      <fieldset aria-describedby={textError === null ? undefined : `${id}-error`} disabled={!allowed}>
        <legend className="visually-hidden">{t("选择回答方式", "Choose an answer")}</legend>
        {options.map(({ option_id, label }) => <label key={option_id} className="interactive-question__option">
          <input type="radio" name={id} checked={choice === option_id} value={option_id}
            onChange={() => edit({ choice: option_id, text })} />
          <span><strong>{option_id.toUpperCase()}.</strong> <bdi>{label}</bdi></span>
        </label>)}
        <label className="interactive-question__option">
          <input type="radio" name={id} checked={custom} value="custom" onChange={() => {
            revealAnswer.current = true;
            edit({ choice: "custom", text });
          }} />
          <span>{other}</span>
        </label>
        {custom ? <textarea rows={3} aria-label={other} value={text}
          onChange={(event) => edit({ choice: "custom", text: event.currentTarget.value })} /> : null}
      </fieldset>
      {textError === null ? null : <p id={`${id}-error`} role="alert">{t(textError, "The answer is too long or contains an invalid character.")}</p>}
      <button ref={submit} className="interactive-session__control interactive-question__send" type="submit" disabled={!formReady}>
        <Send size={14} aria-hidden="true" />{t("发送回答", "Send answer")}
      </button>
    </form> : <ol className="interactive-question__history" type="A">
      {options.map(({ option_id, label }) => <li key={option_id}><bdi>{label}</bdi></li>)}
    </ol>}
  </section>;
}
