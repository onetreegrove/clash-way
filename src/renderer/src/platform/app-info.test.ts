import { describe, expect, it, vi } from 'vitest';

vi.mock('./tauri', () => ({
  invokeCommand: vi.fn()
}));

import { getAppInfo } from './app-info';
import { invokeCommand } from './tauri';

describe('getAppInfo', () => {
  it('uses the Rust get_app_info command', async () => {
    vi.mocked(invokeCommand).mockResolvedValueOnce({ version: '1.9.6', platform: 'darwin' });

    await expect(getAppInfo()).resolves.toEqual({ version: '1.9.6', platform: 'darwin' });
    expect(invokeCommand).toHaveBeenCalledWith('get_app_info');
  });
});
