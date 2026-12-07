// OpenRust sends no analytics: stand-in for @openpanel/web with the same
// surface OpenBot's renderer uses, doing nothing.
export type OpenPanelOptions = Record<string, unknown>;

export class OpenPanelBase {
  constructor(_options?: OpenPanelOptions) {}
  setGlobalProperties(_properties: Record<string, unknown>): void {}
  track(_name: string, _properties?: Record<string, unknown>): Promise<void> {
    return Promise.resolve();
  }
  identify(_payload: Record<string, unknown>): Promise<void> {
    return Promise.resolve();
  }
  clear(): void {}
  ready(): void {}
  flush(): void {}
}
