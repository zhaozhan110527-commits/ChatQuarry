// Minimal Manifest V3 Chrome/Edge ambient declarations (zero external @types/chrome dep).
declare namespace chrome {
  namespace runtime {
    const id: string;
    function getURL(path: string): string;

    interface LastError {
      message?: string;
    }
    const lastError: LastError | undefined;

    interface Port {
      name: string;
      postMessage(message: unknown): void;
      disconnect(): void;
      onMessage: {
        addListener(cb: (msg: unknown) => void): void;
        removeListener(cb: (msg: unknown) => void): void;
      };
      onDisconnect: {
        addListener(cb: () => void): void;
        removeListener(cb: () => void): void;
      };
    }

    function connectNative(application: string): Port;
    function sendMessage<T = unknown>(message: unknown): Promise<T>;

    interface MessageSender {
      id?: string;
      url?: string;
      tab?: {
        id?: number;
        url?: string;
      };
    }

    const onMessage: {
      addListener(
        cb: (
          message: unknown,
          sender: MessageSender,
          sendResponse: (response?: unknown) => void,
        ) => boolean | void,
      ): void;
    };
  }

  namespace tabs {
    interface Tab {
      id?: number;
      url?: string;
    }
    function query(queryInfo: { active?: boolean; currentWindow?: boolean }): Promise<Tab[]>;
    function sendMessage(tabId: number, message: unknown): Promise<unknown>;
  }

  namespace storage {
    interface StorageChange {
      oldValue?: unknown;
      newValue?: unknown;
    }
    interface StorageArea {
      get(keys: string | string[]): Promise<Record<string, unknown>>;
      set(items: Record<string, unknown>): Promise<void>;
      remove(keys: string | string[]): Promise<void>;
    }
    const local: StorageArea;
    const onChanged: {
      addListener(cb: (changes: Record<string, StorageChange>, areaName: string) => void): void;
    };
  }
}
