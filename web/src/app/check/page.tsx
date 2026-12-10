import { Suspense } from "react";
import { CheckScreen } from "./_components/check-screen";

export default function Page() {
  return <Suspense fallback={null}><CheckScreen /></Suspense>;
}
