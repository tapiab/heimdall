/**
 * UI notification utilities for toast messages and loading indicators
 */

type ToastType = 'info' | 'error' | 'success';

let loadingCount = 0;

/**
 * Reset loading count (for testing purposes)
 */
export function resetLoadingCount(): void {
  loadingCount = 0;
}

/**
 * Show a toast notification
 * @param message - Message to display
 * @param type - Type of notification
 * @param duration - Duration in ms (default 4000, 0 for persistent)
 */
export function showToast(
  message: string,
  type: ToastType = 'info',
  duration: number = 4000
): HTMLDivElement | undefined {
  const container = document.getElementById('toast-container');
  if (!container) return undefined;

  const toast = document.createElement('div');
  toast.className = `toast ${type}`;
  toast.textContent = message;

  container.appendChild(toast);

  if (duration > 0) {
    setTimeout(() => {
      toast.style.animation = 'fadeOut 0.3s ease forwards';
      setTimeout(() => toast.remove(), 300);
    }, duration);
  }

  return toast;
}

/**
 * Show an error toast with the error message
 * @param context - What was being attempted
 * @param error - The error that occurred
 */
export function showError(context: string, error: Error | string): void {
  const message = error instanceof Error ? error.message : String(error);
  // Simplify technical error messages for users
  const userMessage = simplifyErrorMessage(message);
  showToast(`${context}: ${userMessage}`, 'error', 6000);
}

/**
 * Simplify technical error messages for end users
 */
function simplifyErrorMessage(message: string): string {
  // Keep STAC-specific errors as-is (they're already informative)
  if (message.includes('STAC')) {
    // Truncate if too long but preserve the prefix
    if (message.length > 150) {
      return `${message.substring(0, 147)}...`;
    }
    return message;
  }
  // File not found
  if (message.includes('No such file') || message.includes('not found')) {
    return 'File not found';
  }
  // Permission denied
  if (message.includes('Permission denied') || message.includes('access denied')) {
    return 'Permission denied - check file permissions';
  }
  // Invalid format - only for local file operations, not API responses
  if (
    (message.includes('not a valid') ||
      message.includes('unsupported') ||
      message.includes('invalid')) &&
    !message.includes('parsing') &&
    !message.includes('response') &&
    !message.includes('HTTP')
  ) {
    return 'Unsupported file format';
  }
  // Network errors
  if (message.includes('fetch') || message.includes('network') || message.includes('timeout')) {
    return 'Network error - check your connection';
  }
  // Keep short messages as-is
  if (message.length < 100) {
    return message;
  }
  // Truncate long messages
  return `${message.substring(0, 97)}...`;
}

/**
 * Show loading indicator
 * @param message - Optional loading message
 */
export function showLoading(message: string = 'Loading...'): void {
  loadingCount++;
  const indicator = document.getElementById('loading-indicator');
  if (indicator) {
    const textEl = indicator.querySelector('span');
    if (textEl) textEl.textContent = message;
    indicator.classList.add('visible');
  }
}

/**
 * Hide loading indicator (only hides when all loading operations complete)
 */
export function hideLoading(): void {
  loadingCount = Math.max(0, loadingCount - 1);
  if (loadingCount === 0) {
    const indicator = document.getElementById('loading-indicator');
    if (indicator) {
      indicator.classList.remove('visible');
    }
  }
}

/**
 * Execute an async operation with loading indicator
 * @param promise - The async operation
 * @param loadingMessage - Message to show while loading
 * @returns The result of the operation
 */
export async function withLoading<T>(
  promise: Promise<T>,
  loadingMessage: string = 'Loading...'
): Promise<T> {
  showLoading(loadingMessage);
  try {
    return await promise;
  } finally {
    hideLoading();
  }
}

export type { ToastType };

export interface ConfirmOptions {
  title: string;
  okLabel?: string;
  cancelLabel?: string;
}

let confirmQueue: Promise<unknown> = Promise.resolve();

/**
 * Ask a yes/no question in an in-app modal. Resolves true for OK, false for
 * Cancel, Escape or a click outside. Prompts are shown one at a time, in call
 * order. Native sheets are avoided: several at once, or one started while the
 * file-open panel is closing, can leave macOS with a stuck, unclickable sheet.
 */
export function confirmDialog(message: string, options: ConfirmOptions): Promise<boolean> {
  const result = confirmQueue.then(() => showConfirm(message, options));
  confirmQueue = result.catch(() => undefined);
  return result;
}

function showConfirm(message: string, options: ConfirmOptions): Promise<boolean> {
  return new Promise(resolve => {
    const backdrop = document.createElement('div');
    backdrop.className = 'modal-backdrop';
    backdrop.setAttribute('role', 'dialog');
    backdrop.setAttribute('aria-modal', 'true');

    const content = document.createElement('div');
    content.className = 'modal-content confirm-dialog';

    const title = document.createElement('h3');
    title.textContent = options.title;
    content.appendChild(title);

    for (const paragraph of message.split('\n\n')) {
      const p = document.createElement('p');
      p.textContent = paragraph;
      content.appendChild(p);
    }

    const buttons = document.createElement('div');
    buttons.className = 'confirm-dialog-buttons';
    const cancel = document.createElement('button');
    cancel.className = 'modal-btn';
    cancel.textContent = options.cancelLabel ?? 'Cancel';
    const ok = document.createElement('button');
    ok.className = 'modal-btn modal-btn-primary';
    ok.textContent = options.okLabel ?? 'OK';
    buttons.append(cancel, ok);
    content.appendChild(buttons);
    backdrop.appendChild(content);

    const listeners = new AbortController();
    const close = (answer: boolean): void => {
      listeners.abort();
      backdrop.remove();
      resolve(answer);
    };
    const onKey = (event: KeyboardEvent): void => {
      // Keep app shortcuts from firing while the prompt is up
      event.stopPropagation();
      if (event.key === 'Escape') {
        event.preventDefault();
        close(false);
      } else if (event.key === 'Enter') {
        event.preventDefault();
        close(true);
      }
    };

    ok.addEventListener('click', () => close(true));
    cancel.addEventListener('click', () => close(false));
    backdrop.addEventListener('click', event => {
      if (event.target === backdrop) close(false);
    });
    document.addEventListener('keydown', onKey, { capture: true, signal: listeners.signal });

    document.body.appendChild(backdrop);
    ok.focus();
  });
}
