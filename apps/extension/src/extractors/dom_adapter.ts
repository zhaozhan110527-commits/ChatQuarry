/**
 * Minimal read-only DOM interface satisfied natively by browser `Document`/`Element`
 * and by our zero-dependency Node HTML parser in synthetic fixture tests.
 */

export interface DomNodeLike {
  readonly nodeType: number; // 1 = Element, 3 = Text
  readonly textContent: string | null;
  readonly childNodes: ArrayLike<DomNodeLike>;
  readonly parentElement: DomElementLike | null;
}

export interface DomElementLike extends DomNodeLike {
  readonly tagName: string;
  getAttribute(name: string): string | null;
  querySelector(selector: string): DomElementLike | null;
  querySelectorAll(selector: string): ArrayLike<DomElementLike>;
}

export interface DomDocumentLike {
  readonly title: string;
  querySelector(selector: string): DomElementLike | null;
  querySelectorAll(selector: string): ArrayLike<DomElementLike>;
}
