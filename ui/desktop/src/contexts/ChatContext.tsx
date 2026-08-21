import React, { createContext, useContext, ReactNode, useMemo, useCallback } from 'react';
import { ChatType } from '../types/chat';
import { Recipe } from '../recipe';

// TODO(Douwe): We should not need this anymore
export const DEFAULT_CHAT_TITLE = 'New Chat';

interface ChatContextType {
  sessionId: string;
  name: string;
  recipe?: Recipe | null;
  recipeParameterValues?: Record<string, string> | null;
  setChat: (chat: ChatType) => void;
  resetChat: () => void;
  hasActiveSession: boolean;
  setRecipe: (recipe: Recipe | null) => void;
  clearRecipe: () => void;
  // Context identification
  contextKey: string; // 'hub' or 'pair-{sessionId}'
}

const ChatContext = createContext<ChatContextType | undefined>(undefined);

interface ChatProviderProps {
  children: ReactNode;
  chat: ChatType;
  setChat: (chat: ChatType) => void;
  contextKey?: string; // Optional context key, defaults to 'hub'
}

export const ChatProvider: React.FC<ChatProviderProps> = ({
  children,
  chat,
  setChat,
  contextKey = 'hub',
}) => {
  const resetChat = useCallback(() => {
    setChat({
      sessionId: '',
      name: DEFAULT_CHAT_TITLE,
      messages: [],
      recipe: null,
      recipeParameterValues: null,
    });
  }, [setChat]);

  const setRecipe = useCallback(
    (recipe: Recipe | null) => {
      setChat({
        ...chat,
        recipe: recipe,
        recipeParameterValues: null,
      });
    },
    [chat, setChat]
  );

  const clearRecipe = useCallback(() => {
    setChat({
      ...chat,
      recipe: null,
    });
  }, [chat, setChat]);

  const hasActiveSession = chat.messages.length > 0;

  const value: ChatContextType = useMemo(
    () => ({
      sessionId: chat.sessionId,
      name: chat.name,
      recipe: chat.recipe,
      recipeParameterValues: chat.recipeParameterValues,
      setChat,
      resetChat,
      hasActiveSession,
      setRecipe,
      clearRecipe,
      contextKey,
    }),
    [
      chat.sessionId,
      chat.name,
      chat.recipe,
      chat.recipeParameterValues,
      chat.messages.length,
      setChat,
      resetChat,
      setRecipe,
      clearRecipe,
      contextKey,
    ]
  );

  return <ChatContext.Provider value={value}>{children}</ChatContext.Provider>;
};

export const useChatContext = (): ChatContextType | null => {
  const context = useContext(ChatContext);
  return context || null;
};
