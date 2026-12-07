// Copyright (C) 2017-2026 Smart code 203358507

/**
 * The Variants column while AI is the subtitles language: one row per audio
 * track transcribed ("From English audio"), then a "+" pill that opens a small
 * picker of the tracks not added yet. Picking a row shows that transcript
 * (and generates it); the audio heard never changes. Rules and their tests:
 * routes/Player/aiVariants.js, tests/aiVariants.spec.js.
 */

import React, { useCallback, useState } from 'react';
import { useTranslation } from 'react-i18next';
import { Plus } from 'lucide-react';
import { languages } from 'rillio/common';
import { Button, cn } from 'rillio/components/ui';
import type { AiVariantRow, AiVariantShown } from '../../useSubtitles.types';

type Props = {
    variants: AiVariantShown[],
    addable: AiVariantRow[],
    selected: number | null,
    onSelect: (aid: number) => void,
    onAdd: (aid: number) => void,
};

// min-h, not h: a wrapped label makes the row taller.
const ROW = 'mb-2 flex h-auto min-h-16 w-full rounded-card px-6 py-2 hover:bg-surface-hover';
const PILL = 'mb-2 flex h-10 w-full flex-row items-center gap-3 rounded-full px-5 hover:bg-surface-hover';

const AiVariants = ({ variants, addable, selected, onSelect, onAdd }: Props) => {
    const { t } = useTranslation();
    const [picking, setPicking] = useState(false);
    const label = useCallback((row: AiVariantRow) => row.language !== null ?
        t('SUBTITLES_AI_FROM_AUDIO', { language: languages.label(row.language) ?? row.language })
        :
        t('SUBTITLES_AI_FROM_AUDIO_TRACK', { number: row.number }), [t]);
    const add = useCallback((aid: number) => {
        setPicking(false);
        onAdd(aid);
    }, [onAdd]);

    return (
        <div className={'flex-1 self-stretch overflow-y-auto px-4'}>
            {variants.map((row) => (
                <Button
                    key={row.aid}
                    variant={'ghost'}
                    title={label(row)}
                    data-aid={row.aid}
                    onClick={() => onSelect(row.aid)}
                    className={cn(ROW, selected === row.aid && 'bg-accent-soft')}
                >
                    <div className={'flex min-w-0 flex-1 flex-col items-start gap-1'}>
                        {/* Wraps rather than truncates: "From English audio" was cut to "From English au..." in the column's width
                            (the kit Button is whitespace-nowrap, so the label opts back into normal wrapping). */}
                        <div className={'min-w-0 whitespace-normal break-words text-left text-[1.1rem] leading-6 text-fg'}>{label(row)}</div>
                        {/* A layout that fails keeps the last good one on screen; the row says so for as long as the error
                            holds (useSubtitles.pushGenerated), with the error's short message. */}
                        {
                            row.layout.error !== null ?
                                <div className={'w-full truncate text-left text-[0.9rem] text-danger'} title={row.layout.error} data-layout-failed={'true'}>
                                    {t('SUBTITLES_AI_LAYOUT_FAILED', { message: row.layout.error })}
                                </div>
                                :
                                <div className={'truncate text-[0.9rem] text-fg-muted'}>{t('SUBTITLES_AI')}</div>
                        }
                        {
                            row.layout.dropped > 0 ?
                                <div className={'truncate text-[0.9rem] text-warning'} data-layout-dropped={row.layout.dropped}>
                                    {t('SUBTITLES_AI_LINES_DROPPED', { count: row.layout.dropped })}
                                </div>
                                :
                                null
                        }
                    </div>
                    {
                        row.layout.error !== null ?
                            <div className={'ml-4 size-2 flex-none rounded-full bg-danger'} />
                            :
                            selected === row.aid ? <div className={'ml-4 size-2 flex-none rounded-full bg-primary'} /> : null
                    }
                </Button>
            ))}
            <Button
                variant={'ghost'}
                title={t('SUBTITLES_AI_ADD_VARIANT')}
                aria-expanded={picking}
                data-ai-add={'true'}
                onClick={() => setPicking((open) => !open)}
                className={cn(PILL, picking && 'bg-surface-hover')}
            >
                <Plus className={'size-4 flex-none text-fg'} />
                <div className={'flex-1 truncate text-left text-[1rem] text-fg'}>{t('SUBTITLES_AI_ADD_VARIANT')}</div>
            </Button>
            {
                picking ?
                    <div className={'mb-2 pl-4'} data-ai-picker={'true'}>
                        <div className={'px-1 pb-2 pt-1 text-[0.9rem] text-fg-muted'}>{t('SUBTITLES_AI_PICK_AUDIO')}</div>
                        {
                            addable.length > 0 ?
                                addable.map((row) => (
                                    <Button
                                        key={row.aid}
                                        variant={'ghost'}
                                        title={label(row)}
                                        data-add-aid={row.aid}
                                        onClick={() => add(row.aid)}
                                        className={PILL}
                                    >
                                        <div className={'flex-1 truncate text-left text-[1rem] text-fg'}>{label(row)}</div>
                                    </Button>
                                ))
                                :
                                <div className={'px-1 pb-2 text-[0.9rem] text-fg-muted'}>{t('SUBTITLES_AI_ALL_ADDED')}</div>
                        }
                        {/*
                          * The seam for translation: a "Translate to:" section
                          * goes here, listing TRANSLATION_TARGETS (aiVariants.js).
                          * Empty until a translator exists, so the picker shows
                          * no dead option.
                          */}
                    </div>
                    :
                    null
            }
        </div>
    );
};

export default AiVariants;
