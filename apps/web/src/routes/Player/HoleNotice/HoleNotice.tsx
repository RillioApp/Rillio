// Copyright (C) 2017-2026 Smart code 203358507

/**
 * "Skipped 0:04, no peer has this part": shown for a few seconds when the
 * shell moves playback past a hole in the torrent (see ../holeSkip.js). Same
 * pill as the property Indicator, placed right above it (Player.tsx
 * HOLE_NOTICE_LAYER) so the two never overlap.
 */

import React, { useEffect, useRef, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Presence } from 'rillio/components';
import { cn } from 'rillio/components/ui/cn';
import { usePlatform } from 'rillio/common';

const { HOLE_NOTICE_MS, skippedLabel, skippedSeconds } = require('../holeSkip');

type Props = {
    className: string,
};

const HoleNotice = ({ className }: Props) => {
    const { t } = useTranslation();
    const { shell } = usePlatform();
    const [label, setLabel] = useState<string | null>(null);
    const timeout = useRef<ReturnType<typeof setTimeout> | null>(null);

    useEffect(() => {
        const onSkipped = (payload: unknown) => {
            setLabel(skippedLabel(skippedSeconds(payload)));
            timeout.current && clearTimeout(timeout.current);
            timeout.current = setTimeout(() => setLabel(null), HOLE_NOTICE_MS);
        };
        shell.on('rillio-hole-skipped', onSkipped);
        return () => {
            shell.off('rillio-hole-skipped', onSkipped);
            timeout.current && clearTimeout(timeout.current);
        };
    }, []);

    return (
        <Presence when={label !== null} duration={300}>
            <div className={cn('absolute flex h-16 select-none items-center justify-center', className)}>
                <div className={'flex h-full flex-none items-center justify-center rounded-full border border-line bg-glass-panel px-8 text-center font-bold text-fg shadow-elevated backdrop-blur-(--glass-blur)'}>
                    {t('PLAYER_HOLE_SKIPPED', { duration: label })}
                </div>
            </div>
        </Presence>
    );
};

export default HoleNotice;
