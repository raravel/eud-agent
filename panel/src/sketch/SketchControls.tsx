import { Fragment, useState } from "react";
import { useTranslation } from "react-i18next";
import { Group } from "fabric";
import {
  AlignStartHorizontal, AlignStartVertical, ArrowLeftRight, ArrowUpRight, BringToFront,
  Check, ChevronDown, Circle, CircleDot, Copy, Diamond, Eraser, Grid3X3, Group as GroupIcon,
  Hand, Highlighter, MessageSquare, Minus, MousePointer2, Pen, SendToBack,
  SlidersHorizontal, Spline, Square, SquareRoundCorner, Trash2, Triangle, Type, Ungroup, type LucideIcon,
} from "lucide-react";
import { Badge } from "@/components/ui/badge";
import { Button } from "@/components/ui/button";
import { Input } from "@/components/ui/input";
import { Label } from "@/components/ui/label";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Separator } from "@/components/ui/separator";
import { Slider } from "@/components/ui/slider";
import { Switch } from "@/components/ui/switch";
import { ToggleGroup, ToggleGroupItem } from "@/components/ui/toggle-group";
import { Tooltip, TooltipContent, TooltipTrigger } from "@/components/ui/tooltip";
import { tools, type Drawing, type Tool } from "./drawing";

const icons: Record<Tool, LucideIcon> = {
  select: MousePointer2, pan: Hand, pen: Pen, marker: Highlighter, eraser: Eraser,
  line: Minus, curve: Spline, arrow: ArrowUpRight, both: ArrowLeftRight, rectangle: Square,
  rounded: SquareRoundCorner, ellipse: Circle, triangle: Triangle, diamond: Diamond,
  text: Type, bubble: MessageSquare, number: CircleDot,
};
export const shortcuts: Record<string, Tool> = {
  v: "select", h: "pan", p: "pen", e: "eraser", r: "rectangle", o: "ellipse", a: "arrow", t: "text",
};
const colors = ["#e83f52", "#f97316", "#facc15", "#16a34a", "#1285ed", "#9333ea", "#18181b", "#ffffff"];

export function IconButton({ name, icon: Icon, onClick, disabled, shortcut }: {
  name: string;
  icon: LucideIcon;
  onClick: () => void;
  disabled?: boolean;
  shortcut?: string;
}) {
  const { t } = useTranslation();
  const label = t("sketch." + name);
  return (
    <Tooltip>
      <TooltipTrigger asChild>
        <Button type="button" size="icon-sm" variant="ghost" disabled={disabled} aria-label={label} onClick={onClick}>
          <Icon />
        </Button>
      </TooltipTrigger>
      <TooltipContent>{label}{shortcut && <kbd className="ml-2 opacity-70">{shortcut}</kbd>}</TooltipContent>
    </Tooltip>
  );
}

type ControlProps = { board: Drawing; disabled: boolean };

export function DrawingTools({ board, disabled }: ControlProps) {
  const { t } = useTranslation();
  return (
    <div className="flex justify-center border-b bg-card px-2 py-1.5">
      <ToggleGroup type="single" aria-label={t("sketch.tools")} value={board.tool}
        onValueChange={(tool) => { if (tool) board.use(tool as Tool); }}
        disabled={disabled} spacing={1} className="flex-wrap justify-center gap-0.5">
        {tools.map((name) => {
          const Icon = icons[name];
          const key = Object.keys(shortcuts).find((key) => shortcuts[key] === name);
          const label = t("sketch." + name);
          return (
            <Fragment key={name}>
              {["pen", "line", "rectangle", "text"].includes(name) &&
                <Separator orientation="vertical" className="mx-1 data-[orientation=vertical]:h-5" />}
              <Tooltip>
                <TooltipTrigger asChild>
                  <span className="inline-flex">
                    <ToggleGroupItem value={name} aria-label={label}
                      className="size-8 px-0 text-muted-foreground data-[state=on]:bg-primary/15 data-[state=on]:text-primary md:size-9">
                      <Icon className="size-[18px]" />
                    </ToggleGroupItem>
                  </span>
                </TooltipTrigger>
                <TooltipContent>{label}{key && <kbd className="ml-2 opacity-70">{key.toUpperCase()}</kbd>}</TooltipContent>
              </Tooltip>
            </Fragment>
          );
        })}
      </ToggleGroup>
    </div>
  );
}

function ColorControl({ board }: { board: Drawing }) {
  const { t } = useTranslation();
  const color = board.style.color;
  const [draft, setDraft] = useState(color);
  function update(next: string) {
    setDraft(next);
    if (/^#[0-9a-f]{6}$/i.test(next)) board.styleChange({ color: next.toLowerCase() });
  }
  return (
    <Popover onOpenChange={() => setDraft(color)}>
      <PopoverTrigger asChild>
        <Button type="button" variant="outline" size="sm" aria-label={t("sketch.color")}>
          <span className="size-4 rounded-full border border-foreground/20" style={{ backgroundColor: color }} />
          <ChevronDown className="size-3 text-muted-foreground" />
        </Button>
      </PopoverTrigger>
      <PopoverContent align="start" collisionPadding={12} className="w-64 space-y-4" sideOffset={8}>
        <div className="flex items-center justify-between gap-2">
          <Label>{t("sketch.color")}</Label>
          <Input aria-label={t("sketch.hex")} maxLength={7} value={draft} className="h-8 w-24 font-mono text-xs"
            aria-invalid={!/^#[0-9a-f]{6}$/i.test(draft)}
            onChange={(e) => update(e.target.value)} onBlur={() => setDraft(color)} />
        </div>
        <ToggleGroup type="single" value={color} spacing={1} aria-label={t("sketch.color")}
          className="grid w-full grid-cols-8 gap-1" onValueChange={(v) => { if (v) update(v); }}>
          {colors.map((swatch) => (
            <ToggleGroupItem key={swatch} value={swatch} aria-label={swatch}
              className="size-6 rounded-full border border-foreground/15 px-0"
              style={{ backgroundColor: swatch }}>
              {color === swatch && <Check className={["#ffffff", "#facc15"].includes(swatch) ? "text-black" : "text-white"} />}
            </ToggleGroupItem>
          ))}
        </ToggleGroup>
        {["R", "G", "B"].map((name, i) => {
          const index = 1 + i * 2;
          const value = parseInt(color.slice(index, index + 2), 16);
          return <div key={name} className="flex items-center gap-3 text-xs">
            <span className="w-3">{name}</span>
            <Slider min={0} max={255} step={1} value={[value]} aria-label={name}
              onValueChange={([n]) => update(color.slice(0, index) + n.toString(16).padStart(2, "0") + color.slice(index + 2))} />
            <span className="w-7 text-right tabular-nums text-muted-foreground">{value}</span>
          </div>;
        })}
      </PopoverContent>
    </Popover>
  );
}

export function GridOptions({ board }: { board: Drawing }) {
  const { t } = useTranslation();
  return (
    <Popover>
      <PopoverTrigger asChild>
        <Button type="button" size="sm" variant={board.grid || board.snap || board.coordinates ? "secondary" : "ghost"}
          aria-label={t("sketch.eud")}>
          <Grid3X3 /><span className="hidden lg:inline">{t("sketch.eud")}</span><ChevronDown className="size-3" />
        </Button>
      </PopoverTrigger>
      <PopoverContent align="end" className="w-52 space-y-3">
        <p className="text-xs font-medium text-muted-foreground">{t("sketch.eud")}</p>
        {(["grid", "snap", "coordinates"] as const).map((name) => (
          <Label key={name} className="justify-between">
            {t("sketch." + name)}
            <Switch checked={board[name]} aria-label={t("sketch." + name)} onCheckedChange={(next) => {
              board[name] = next;
              board.canvas.requestRenderAll();
              board.record();
            }} />
          </Label>
        ))}
      </PopoverContent>
    </Popover>
  );
}

function StyleOptions({ board, tool }: { board: Drawing; tool?: Tool }) {
  const { t } = useTranslation();
  const { style } = board;
  const shape = tool && ["rectangle", "rounded", "ellipse", "triangle", "diamond", "bubble"].includes(tool);
  const text = tool === "text" || tool === "number";
  const stroke = tool && !text;
  const sliders: ("width" | "opacity" | "size")[] = [];
  if (stroke) sliders.push("width");
  if (text && !(tool === "number" && board.canvas.getActiveObject())) sliders.push("size");
  sliders.push("opacity");
  return <>
    {sliders.map((key) => {
      const opacity = key === "opacity";
      const value = opacity ? Math.round(style.opacity * 100) : style[key];
      return <div key={key} className="flex items-center gap-2 text-xs whitespace-nowrap">
        <span>{t("sketch." + key)}</span>
        <Slider className="w-20" aria-label={t("sketch." + key)} value={[value]}
          min={key === "width" ? 1 : 10} max={opacity ? 100 : key === "size" ? 96 : 24}
          step={opacity ? 5 : 1} onValueChange={([n]) => board.styleChange({ [key]: opacity ? n / 100 : n }, false)}
          onValueCommit={() => { if (board.canvas.getActiveObject()) board.record(); }} />
        <span className="w-9 text-right tabular-nums text-muted-foreground">{value}{opacity ? "%" : " px"}</span>
      </div>;
    })}
    {(["fill", "dash"] as const).map((name) => (name === "fill" ? shape : stroke) && (
      <Label key={name} className="text-xs">
        <Switch aria-label={t("sketch." + name)} checked={style[name]}
          onCheckedChange={(next) => board.styleChange({ [name]: next })} />
        {t("sketch." + name)}
      </Label>
    ))}
  </>;
}

export function Properties({ board, disabled }: ControlProps) {
  const { t } = useTranslation();
  const items = board.canvas.getActiveObjects();
  const count = items.length;
  const tool = board.tool === "select" ? (items[0] as { mark?: Tool } | undefined)?.mark : board.tool;
  const passive = !count && (!tool || tool === "pan" || tool === "eraser");
  const action = (name: string, icon: LucideIcon) =>
    <IconButton name={name} icon={icon} disabled={disabled} onClick={() => void board.action(name)} />;
  const styleTool = count > 1 ? undefined : tool;
  return <>
    <Badge variant="secondary" className="hidden sm:inline-flex">
      {count > 1 ? t("sketch.selected", { count }) : t("sketch." + (tool ?? "select"))}
    </Badge>
    {passive ? (
      <span className="hidden text-xs text-muted-foreground md:inline">
        {t(tool === "pan" ? "sketch.panHint" : tool === "eraser" ? "sketch.eraseHint" : "sketch.selectionHint")}
      </span>
    ) : <>
      {styleTool && <ColorControl board={board} />}
      <div className={count ? "hidden items-center gap-4 min-[1380px]:flex" : "hidden items-center gap-4 min-[1100px]:flex"}>
        <StyleOptions board={board} tool={styleTool} />
      </div>
      <Popover>
        <PopoverTrigger asChild>
          <Button type="button" size="sm" variant="outline" className={count ? "min-[1380px]:hidden" : "min-[1100px]:hidden"}>
            <SlidersHorizontal />
            {t("sketch.properties")}<ChevronDown className="size-3" />
          </Button>
        </PopoverTrigger>
        <PopoverContent align="start" className="flex w-60 flex-col items-start gap-4">
          <StyleOptions board={board} tool={styleTool} />
        </PopoverContent>
      </Popover>
    </>}
    {!!count && (
      <div className="flex items-center gap-0.5">
        {action("copy", Copy)}{action("delete", Trash2)}
        {action("front", BringToFront)}{action("backward", SendToBack)}
        {count > 1 && <>
          {action("group", GroupIcon)}{action("alignX", AlignStartVertical)}{action("alignY", AlignStartHorizontal)}
        </>}
        {count === 1 && items[0] instanceof Group && tool !== "number" && action("ungroup", Ungroup)}
      </div>
    )}
  </>;
}
