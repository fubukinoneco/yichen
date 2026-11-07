export type ConversationQuestion = Readonly<{ prompt: string; subject?: string | null }>;

export function interactionQuestionText(question: ConversationQuestion): string {
  return question.subject ? `${question.subject}\n\n${question.prompt}` : question.prompt;
}

export function containsInteractionQuestion(text: string, question: ConversationQuestion): boolean {
  const content = interactionQuestionText(question);
  return content.length > 0 && (text === content || text.startsWith(`${content}\n`) || text.endsWith(`\n${content}`) || text.includes(`\n${content}\n`));
}
