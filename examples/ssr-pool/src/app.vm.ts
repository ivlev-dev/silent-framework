import { computed, Head, lazy, reactive, ViewModel } from "@ivlev-dev/silent-core";
import { SlowPanel } from "./slow-panel";

/** Аргументы рендера: structured-cloneable, чтобы их можно было отдать воркеру. */
export interface RenderArgs {
  readonly [key: string]: unknown;
  readonly title: string;
  readonly delayMs?: number | undefined;
  readonly late?: boolean | undefined;
  readonly fail?: boolean | undefined;
  /** Метка запроса для e2e-проверки изоляции стримов. */
  readonly req?: string | undefined;
}

type PanelProps = {
  readonly req: string;
  readonly title: string;
  readonly late: boolean;
};

export class AppVM extends ViewModel<RenderArgs> {
  @reactive accessor clicks = 0;

  Panel!: (props: PanelProps) => Node;

  @computed get title(): string {
    return this.props.title;
  }

  @computed get req(): string {
    return this.props.req ?? "main";
  }

  @computed get delayMs(): number {
    return Math.max(0, this.props.delayMs ?? 0);
  }

  @computed get late(): boolean {
    return this.props.late === true;
  }

  @computed get fail(): boolean {
    return this.props.fail === true;
  }

  created(): void {
    Head({ title: this.title });
    const req = this.req;
    const delayMs = this.delayMs;
    const fail = this.fail;
    this.Panel = lazy<PanelProps>(async () => {
      if (delayMs > 0) {
        await new Promise<void>((resolve) => {
          setTimeout(resolve, delayMs);
        });
      }
      if (fail) {
        throw new Error(`ssr-pool: панель упала (req=${req})`);
      }
      return { default: SlowPanel };
    });
  }

  increment(): void {
    this.clicks += 1;
  }
}
