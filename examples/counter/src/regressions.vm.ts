import { reactive, ViewModel } from "@ivlev-dev/silent-core";

type TickHost = typeof globalThis & { __silentTick?: () => void };

export class RegressionsVM extends ViewModel<Record<string, never>> {
  @reactive accessor open = true;
  @reactive accessor text = "hello";
  @reactive accessor other = 0;
  @reactive accessor selected = "b";
  @reactive accessor name = "Ann";

  created(): void {
    const host = globalThis as TickHost;
    host.__silentTick = () => {
      this.tick();
    };
  }

  tick(): void {
    this.other += 1;
  }

  setText(value: string): void {
    this.text = value;
  }

  setSelected(value: string): void {
    this.selected = value;
  }

  setName(value: string): void {
    this.name = value;
  }
}
