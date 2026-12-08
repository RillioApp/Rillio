// Copyright (C) 2017-2026 Smart code 203358507

/**
 * The player's prompt region: ONE column in the bottom-right corner that owns
 * the position of every prompt there (skip intro, up next, the preload offer,
 * and the toasts raised while the player is open). Before it, each prompt
 * placed itself and they overlapped in the same corner.
 *
 *  - Prompts register with <PromptSlot id urgency when> and render through a
 *    portal into the box the region gives them; toasts arrive through the
 *    toast adapter's sink (claimToastSink), so their call sites are unchanged.
 *  - Order comes from promptOrder.js: time-bound closest to the controls,
 *    then offers, then information; each of the player's own prompts has a
 *    fixed place inside its urgency (never arrival order), toasts sit beyond
 *    them, the newest closest to the corner.
 *  - The column never grows past the space above the control bar: when the
 *    prompts would not fit, the oldest informational toast leaves first
 *    (then the oldest offer toast), so nothing is cut off.
 *  - The column sits above the control bar while the chrome shows and settles
 *    down when it hides, the same way for every prompt. Entering and leaving
 *    prompts animate, and the rest slide to their new places (motion layout).
 *  - Where it sits comes from promptPlacement.js: while a corner menu is open
 *    the region steps out of the way (hidden, inert) and the toast countdowns
 *    wait; while the episode drawer is open it moves left of the drawer and
 *    stays live, so the drawer's own actions are answered while it is open.
 *  - Every control is a plain focusable button with a tabindex, so Tab and
 *    the gamepad's spatial navigation (which looks for [tabindex]) reach it.
 */

import React from 'react';
import { useTranslation } from 'react-i18next';
import { createPortal } from 'react-dom';
import { AnimatePresence, m } from 'motion/react';
import { X } from 'lucide-react';
import { cn } from 'rillio/components/ui/cn';
import { LazyMotionProvider, DURATION, EASE } from 'rillio/components/ui/motion';
import {
    claimToastSink,
    runToastAction,
    selectToast,
    toastIcon,
    type SinkToast,
    type ToastSink,
} from 'rillio/components/ui/use-toast';

const { orderPrompts, toastUrgency, toastToDrop } = require('./promptOrder');
const { createCountdown } = require('rillio/components/ui/toastLifecycle');

// The glass the region's cards share (the player menus' material).
export const PROMPT_PANEL = 'rounded-card border border-line bg-glass-panel shadow-elevated backdrop-blur-(--glass-blur)';

// Space between two prompts. Matches the 0.5rem gap of the player's other
// stacked controls (the control bar's button rows).
const GAP = 'gap-2';
// Where the column rests while the chrome is hidden: the same 2rem inset the
// player keeps from its other edges (the nav bar's top padding). Raised, it
// clears the control bar by --player-chrome-clearance (tailwind.css).
const RESTING_BOTTOM = 'bottom-8';
const RAISED_BOTTOM = 'bottom-(--player-chrome-clearance)';
// The column's top limit: below the player's nav bar row (back arrow and
// title, 2rem inset plus its 3rem row), so a prompt never covers the title.
const TOP_LIMIT = 'top-20';
// Its right edge: 4rem in from the window's in its corner; beside the open
// episode drawer, the drawer's width (--player-drawer-width) plus a 2rem gap.
// Either way it keeps 4rem from the left edge.
const IN_CORNER = 'right-16 max-w-[calc(100%-8rem)]';
const BESIDE_DRAWER = 'right-[calc(var(--player-drawer-width)+2rem)] max-w-[calc(100%-var(--player-drawer-width)-6rem)]';

type StackApi = {
    register: (key: string) => void;
    unregister: (key: string) => void;
    elements: Record<string, HTMLElement | undefined>;
};

const PromptStackContext = React.createContext<StackApi | null>(null);

type SlotEntry = { key: string };
type ToastEntry = { toast: SinkToast; seq: number; countdown: any; held: boolean };

type Props = {
    // The player chrome (control bar) is showing.
    raised: boolean;
    // Where the region sits (promptPlacement.js).
    placement: 'corner' | 'besideDrawer' | 'hidden';
    // The pointer rests on the region: the player keeps its chrome up so the
    // column does not drop out from under the pointer.
    onHoldChange: (holding: boolean) => void;
    children?: React.ReactNode;
};

// React 18 has no typed `inert` prop; a string attribute passes through to
// the DOM, where an empty value turns it on.
const INERT = { inert: '' } as {};

const ITEM_TRANSITION ={ duration: DURATION.base, ease: EASE.smooth };

const PromptStack = ({ raised, placement, onHoldChange, children }: Props) => {
    const hidden = placement === 'hidden';
    const seq = React.useRef(0);
    const [slots, setSlots] = React.useState<SlotEntry[]>([]);
    const [elements, setElements] = React.useState<Record<string, HTMLElement | undefined>>({});

    const register = React.useCallback((key: string) => {
        setSlots((prev) => prev.some((slot) => slot.key === key) ? prev : [...prev, { key }]);
    }, []);
    const unregister = React.useCallback((key: string) => {
        setSlots((prev) => prev.some((slot) => slot.key === key) ? prev.filter((slot) => slot.key !== key) : prev);
    }, []);

    // One stable ref callback per key: an inline one would be called with
    // null and the element on every render and loop through setElements.
    const refCallbacks = React.useRef(new Map<string, (el: HTMLElement | null) => void>());
    const refFor = (key: string) => {
        let callback = refCallbacks.current.get(key);
        if (callback === undefined) {
            callback = (el: HTMLElement | null) => {
                setElements((prev) => {
                    const next = el ?? undefined;
                    if (prev[key] === next) return prev;
                    const copy = { ...prev };
                    if (next === undefined) delete copy[key]; else copy[key] = next;
                    return copy;
                });
            };
            refCallbacks.current.set(key, callback);
        }
        return callback;
    };

    // Toasts: the region owns them while it is mounted.
    const toastsRef = React.useRef<ToastEntry[]>([]);
    const [, setToastsVersion] = React.useState(0);
    const toastsChanged = () => setToastsVersion((v) => v + 1);
    const hiddenRef = React.useRef(hidden);

    const runs = (entry: ToastEntry) => !entry.held && !hiddenRef.current;

    const closeToast = React.useCallback((id: string) => {
        const entry = toastsRef.current.find((e) => e.toast.id === id);
        if (entry === undefined) return;
        toastsRef.current = toastsRef.current.filter((e) => e !== entry);
        entry.toast.lifecycle.close();
        toastsChanged();
    }, []);

    React.useLayoutEffect(() => {
        const sink: ToastSink = {
            add: (toast) => {
                const now = Date.now();
                const countdown = createCountdown(toast.durationMs, now);
                const entry: ToastEntry = { toast, seq: ++seq.current, countdown, held: false };
                if (!runs(entry)) countdown.pause(now);
                toastsRef.current = [...toastsRef.current, entry];
                toastsChanged();
            },
            has: (id) => toastsRef.current.some((e) => e.toast.id === id),
            remove: closeToast,
            clear: () => {
                const all = toastsRef.current;
                toastsRef.current = [];
                all.forEach((e) => e.toast.lifecycle.close());
                toastsChanged();
            },
            drain: () => {
                const now = Date.now();
                const all = toastsRef.current;
                toastsRef.current = [];
                return all.map((e) => ({ toast: e.toast, remainingMs: e.countdown.remainingAt(now) }));
            },
        };
        return claimToastSink(sink);
    }, []);

    // Pause or resume every countdown when the region hides or shows.
    React.useEffect(() => {
        hiddenRef.current = hidden;
        const now = Date.now();
        toastsRef.current.forEach((e) => (runs(e) ? e.countdown.resume(now) : e.countdown.pause(now)));
        toastsChanged();
    }, [hidden]);

    // One timer, for the toast that runs out first.
    const toastEntries = toastsRef.current;
    React.useEffect(() => {
        const now = Date.now();
        const running = toastEntries.filter((e) => !e.countdown.paused());
        if (running.length === 0) return;
        const soonest = Math.min(...running.map((e) => e.countdown.remainingAt(now)));
        if (!isFinite(soonest)) return;
        const timer = setTimeout(() => {
            const at = Date.now();
            toastsRef.current
                .filter((e) => !e.countdown.paused() && e.countdown.remainingAt(at) <= 0)
                .forEach((e) => closeToast(e.toast.id));
            toastsChanged();
        }, soonest);
        return () => clearTimeout(timer);
    });

    const holdToast = (id: string, held: boolean) => {
        const entry = toastsRef.current.find((e) => e.toast.id === id);
        if (entry === undefined || entry.held === held) return;
        entry.held = held;
        const now = Date.now();
        if (runs(entry)) entry.countdown.resume(now); else entry.countdown.pause(now);
        toastsChanged();
    };

    const api = React.useMemo<StackApi>(() => ({ register, unregister, elements }), [register, unregister, elements]);

    const ordered: { key: string; isToast?: boolean; urgency?: string; toast?: SinkToast }[] = orderPrompts([
        ...slots,
        ...toastEntries.map((e) => ({ key: e.toast.id, isToast: true, urgency: toastUrgency(e.toast.item), seq: e.seq, toast: e.toast })),
    ]);

    // The height cap: the column spans from TOP_LIMIT to its bottom; when the
    // prompts in it need more than that, a toast leaves (toastToDrop picks
    // the oldest informational one first). Measured after every render and on
    // every resize of the column (the player window, the chrome raising it).
    const columnRef = React.useRef<HTMLDivElement>(null);
    React.useLayoutEffect(() => {
        const column = columnRef.current;
        if (column === null) return;
        // Leaving prompts are popped out of the flow (popLayout, absolute).
        const boxes = Array.from(column.children).filter((el) => getComputedStyle(el).position !== 'absolute');
        const gap = parseFloat(getComputedStyle(column).rowGap) || 0;
        const needed = boxes.reduce((sum, el) => sum + el.getBoundingClientRect().height, 0) + gap * Math.max(0, boxes.length - 1);
        if (needed <= column.clientHeight) return;
        const drop = toastToDrop(ordered);
        if (drop === null) {
            console.warn('PromptStack: the player prompts do not fit above the control bar and no toast can leave');
            return;
        }
        closeToast(drop.key);
    });
    React.useEffect(() => {
        const column = columnRef.current;
        if (column === null || typeof ResizeObserver !== 'function') return;
        const observer = new ResizeObserver(() => toastsChanged());
        observer.observe(column);
        return () => observer.disconnect();
    }, []);

    return (
        <PromptStackContext.Provider value={api}>
            {children}
            <LazyMotionProvider full>
                <div
                    ref={columnRef}
                    data-prompt-stack={''}
                    // inert: hidden prompts take no focus and no clicks.
                    {...(hidden ? INERT : {})}
                    // A press on a prompt beside the open drawer leaves the
                    // drawer open (Player's container mousedown closes it
                    // otherwise): the prompt answers what was done in it.
                    onMouseDown={(event) => {
                        (event.nativeEvent as any).promptRegionPress = true;
                    }}
                    className={cn(
                        'pointer-events-none absolute z-0 flex flex-col items-end justify-end',
                        placement === 'besideDrawer' ? BESIDE_DRAWER : IN_CORNER,
                        TOP_LIMIT,
                        GAP,
                        'transition-[bottom,right,opacity] duration-200 ease-(--ease-smooth)',
                        raised ? RAISED_BOTTOM : RESTING_BOTTOM,
                        hidden && 'opacity-0',
                    )}
                >
                    <AnimatePresence mode={'popLayout'} initial={false}>
                        {ordered.map((entry) => (
                            <m.div
                                key={entry.key}
                                layout
                                data-prompt={entry.key}
                                className={'pointer-events-auto'}
                                initial={{ opacity: 0, y: 8 }}
                                animate={{ opacity: 1, y: 0 }}
                                exit={{ opacity: 0, y: 8 }}
                                transition={ITEM_TRANSITION}
                                onPointerEnter={() => onHoldChange(true)}
                                onPointerLeave={() => onHoldChange(false)}
                            >
                                {
                                    entry.toast !== undefined ?
                                        <ToastCard
                                            toast={entry.toast}
                                            onHold={(held) => holdToast(entry.key, held)}
                                            onClose={() => closeToast(entry.key)}
                                        />
                                        :
                                        <div ref={refFor(entry.key)} />
                                }
                            </m.div>
                        ))}
                    </AnimatePresence>
                </div>
            </LazyMotionProvider>
        </PromptStackContext.Provider>
    );
};

type SlotProps = {
    id: string;
    when: boolean;
    children: React.ReactNode;
};

// A prompt in the region. Renders nothing in place: its children go into the
// box the region gives it. While the box plays its exit the last children stay
// in it (inert), so a prompt leaves with its content instead of an empty box.
export const PromptSlot = ({ id, when, children }: SlotProps) => {
    const stack = React.useContext(PromptStackContext);
    if (stack === null) {
        throw new Error(`PromptSlot ${id}: rendered outside a PromptStack`);
    }
    const { register, unregister } = stack;
    React.useLayoutEffect(() => {
        if (when) register(id); else unregister(id);
    }, [when, id]);
    React.useLayoutEffect(() => () => unregister(id), [id]);

    const last = React.useRef<React.ReactNode>(null);
    if (when) last.current = children;
    const element = stack.elements[id];
    if (element === undefined) return null;
    return createPortal(
        // The same wrapper either way, so leaving does not remount the content.
        <div {...(when ? {} : INERT)}>{when ? children : last.current}</div>,
        element,
    );
};

type ToastCardProps = {
    toast: SinkToast;
    onHold: (held: boolean) => void;
    onClose: () => void;
};

// A toast in the region: the same content sonner shows (icon, title, message,
// action, close), on the region's glass.
const ToastCard = ({ toast, onHold, onClose }: ToastCardProps) => {
    const { t } = useTranslation();
    const { item } = toast;
    const selectable = typeof item.onSelect === 'function';
    const onSelect = () => {
        selectToast(toast);
        onClose();
    };
    const onAction = () => {
        runToastAction(toast);
        onClose();
    };
    return (
        <div
            role={'status'}
            className={cn(PROMPT_PANEL, 'relative flex w-[22rem] max-w-full items-start gap-3 p-4 text-fg')}
            onPointerEnter={() => onHold(true)}
            onPointerLeave={() => onHold(false)}
            onFocus={() => onHold(true)}
            onBlur={(event) => {
                if (!event.currentTarget.contains(event.relatedTarget as Node | null)) onHold(false);
            }}
        >
            {
                selectable ?
                    <button
                        type={'button'}
                        tabIndex={0}
                        aria-label={typeof item.title === 'string' && item.title.length > 0 ? item.title : t('BUTTON_ACTIVATE')}
                        className={'absolute inset-0 cursor-pointer rounded-card'}
                        onClick={onSelect}
                    />
                    :
                    null
            }
            <div className={'mt-0.5 flex-none text-fg-muted'}>{toastIcon(item)}</div>
            <div className={'flex min-w-0 flex-1 flex-col gap-1'}>
                {item.title ? <div className={'text-sm font-semibold'}>{item.title}</div> : null}
                {item.message ? <div className={'text-xs text-fg-muted'}>{item.message}</div> : null}
            </div>
            {
                item.action !== undefined ?
                    <button
                        type={'button'}
                        tabIndex={0}
                        onClick={onAction}
                        className={'relative z-10 flex-none self-center rounded-full bg-primary px-3 py-1.5 text-xs font-semibold text-primary-foreground transition hover:brightness-110'}
                    >
                        {item.action.label}
                    </button>
                    :
                    null
            }
            <button
                type={'button'}
                tabIndex={0}
                aria-label={t('PLAYER_PROMPT_DISMISS')}
                title={t('PLAYER_PROMPT_DISMISS')}
                onClick={onClose}
                className={'relative z-10 inline-flex size-6 flex-none items-center justify-center rounded-full text-fg-muted transition hover:bg-surface-hover hover:text-fg'}
            >
                <X className={'size-4'} />
            </button>
        </div>
    );
};

export default PromptStack;
