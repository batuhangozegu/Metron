import { getLocale } from "@/lib/locale-server";
import { getMessages } from "@/lib/messages";
import { IdeasDesk } from "./_components/ideas-desk";

export default async function IdeasPage() {
  const locale = await getLocale();
  const t = getMessages("ideas", locale);
  return <>
    <h1 className="text-title">{t("title")}</h1>
    <p className="mt-2 max-w-3xl text-muted">{t("subtitle")}</p>
    <p role="note" className="mt-3 max-w-3xl border border-caution px-4 py-3 text-small text-caution">{t("disclaimer")}</p>
    <IdeasDesk />
  </>;
}
