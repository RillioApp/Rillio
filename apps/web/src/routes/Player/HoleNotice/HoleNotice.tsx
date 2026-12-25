// Copyright (C) 2017-2026 Smart code 203358507

/**
 * "No peer has this part" with "Skip ahead": shown while playback is stuck at
 * a part of the torrent no peer has, for as long as the shell's offer stands,
 * then the outcome of the skip in one short line (see ../holeSkip.js). Nothing
 * is skipped without the click.
 *
 * Lives in the player's prompt region (PromptStack), which places it, keeps it
 * clear of the centered Indicator pill, and keeps it while the chrome is
 * hidden. It never takes the focus: it does not ask for it on arrival, and a
 * mouse press leaves it where it was. Tab reaches the button, Enter presses it
 * (Space stays the player's play and pause).
 */

import React, { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { usePlatform } from 'rillio/common';
import { PromptSlot } from '../PromptStack/PromptStack';

const { HOLE_NOTICE_EVENT, createHoleNotice, skippedLabel } = require('../holeSkip');

type HoleNoticeState =
    | { kind: 'offer', id: number }
    | { kind: 'skipped', skippedSeconds: number }
    | { kind: 'failed' };

const HoleNotice = () => {
    const { t } = useTranslation();
    const { shell } = usePlatform();
    const [state, setState] = useState<HoleNoticeState | null>(null);
    const notice = useRef<{ onClick: () => void } | null>(null);

    // The shell's on/off/send never change identity (Platform useShell).
    useEffect(() => {
        const current = createHoleNotice({
            send: shell.send,
            onChange: setState,
            onError: (...args: unknown[]) => console.error('Player', ...args),
        });
        notice.current = current;
        shell.on(HOLE_NOTICE_EVENT, current.onSignal);
        return () => {
            shell.off(HOLE_NOTICE_EVENT, current.onSignal);
            current.dispose();
            notice.current = null;
        };
    }, []);

    return (
        <PromptSlot id={'hole'} when={state !== null}>
            <div
                role={'status'}
                className={'flex h-11 select-none items-center gap-3 rounded-full border border-line bg-glass-panel px-1.5 text-sm font-semibold text-fg backdrop-blur-(--glass-blur)'}
            >
                <span className={state?.kind === 'offer' ? 'pl-3' : 'px-3'}>
                    {
                        state?.kind === 'skipped' ?
                            t('PLAYER_HOLE_SKIPPED', { duration: skippedLabel(state.skippedSeconds) })
                            :
                            state?.kind === 'failed' ?
                                t('PLAYER_HOLE_SKIP_FAILED')
                                :
                                t('PLAYER_HOLE_NO_PEER')
                    }
                </span>
                {
                    state?.kind === 'offer' ?
                        <button
                            type={'button'}
                            tabIndex={0}
                            aria-label={t('PLAYER_HOLE_SKIP_AHEAD_LABEL')}
                            onMouseDown={(event) => event.preventDefault()}
                            onClick={() => notice.current?.onClick()}
                            className={'h-8 flex-none cursor-pointer rounded-full bg-accent px-4 text-sm font-semibold text-bg transition hover:brightness-110 focus-visible:outline-2 focus-visible:outline-offset-1 focus-visible:outline-fg'}
                        >
                            {t('PLAYER_HOLE_SKIP_AHEAD')}
                        </button>
                        :
                        null
                }
            </div>
        </PromptSlot>
    );
};

export default HoleNotice;
