/** One compiled UI runs one launch. The Stage 1 disk plugin never receives a picker. */
export interface PickerState {
  readonly rows: readonly {
    readonly id: string;
    readonly title: string;
    readonly endpoint?: string;
  }[];
  readonly filterUnavailable: boolean;
  readonly initialSession?: string;
  readonly ready: () => void;
}

let launch: PickerState | undefined;

export function installPicker(state: PickerState): () => void {
  if (launch) throw new Error("Picker already installed");
  launch = state;
  return (): void => {
    launch = undefined;
  };
}

export function currentPicker(): PickerState | undefined {
  return launch;
}
