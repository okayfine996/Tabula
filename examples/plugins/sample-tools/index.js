import { View, div } from "gpui-kit";
import {
  currentRows,
  generateMockRows,
  maskRows,
  registerCellFormatter,
} from "tabula";

export default class SampleTools extends View {
  init() {
    registerCellFormatter({
      name: "email-mask",
      column: "email",
      style: "mask",
      replacement: "••••@••••",
    });
  }

  render() {
    const rows = currentRows();
    const masked = maskRows(rows, ["email"]);
    const mockRows = generateMockRows(
      [
        { name: "id", type: "integer" },
        { name: "enabled", type: "boolean" },
        { name: "payload", type: "json" },
      ],
      3,
    );

    return div()
      .flex()
      .flex_col()
      .gap_2()
      .p_4()
      .child(div().text_lg().child("Tabula plugin API"))
      .child(div().child(`Visible rows: ${rows.length}`))
      .child(div().child(`Masked preview: ${JSON.stringify(masked.slice(0, 3))}`))
      .child(div().child(`Mock rows: ${JSON.stringify(mockRows)}`));
  }
}
