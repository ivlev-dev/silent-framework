import { reactive, ViewModel } from "@ivlev-dev/silent-core";
import { ProfileForm } from "./profile.form";

export class AppVM extends ViewModel {
  /** `formId` фиксирует DOM-идентификаторы и не зависит от имени класса при минификации. */
  readonly form = new ProfileForm({ formId: "profile" });

  @reactive accessor status = "";

  private disposed = false;

  /** Список id подсказки и ошибки для `aria-describedby`. */
  describedBy(
    id: string,
    hint: string | undefined,
    error: string | undefined,
  ): string | undefined {
    const ids: string[] = [];
    if (hint !== undefined) {
      ids.push(`${id}-hint`);
    }
    if (error !== undefined) {
      ids.push(`${id}-error`);
    }
    return ids.length === 0 ? undefined : ids.join(" ");
  }

  upload(event: Event): void {
    const input = event.currentTarget;
    if (!(input instanceof HTMLInputElement)) {
      return;
    }
    const file = input.files?.[0];
    if (file !== undefined) {
      this.form.upload(file);
    }
  }

  readonly submit = this.form.onSubmit(async (form) => {
    if (this.disposed) {
      return;
    }
    this.status = "";
    await new Promise((resolve) => setTimeout(resolve, 300));
    if (this.disposed) {
      return;
    }
    if (form.email === "taken@example.com") {
      form.setFieldErrors("email", "Этот email уже занят");
      return;
    }
    this.status = `Профиль сохранён: ${form.name}`;
  });

  override dispose(): void {
    this.disposed = true;
    this.form.dispose();
    super.dispose();
  }
}
