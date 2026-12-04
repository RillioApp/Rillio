// Copyright (C) 2017-2024 Smart code 203358507

import React from 'react';
import { t } from 'i18next';
import { cn } from 'rillio/components/ui/cn';

type Props = {
    className?: string,
    icon?: React.ComponentType<{ className?: string }>,
    iconClassName?: string,
    label: string,
    // A translation key for a line under the label: what the option does
    // and what it costs, for the options that need saying.
    description?: string,
    children: React.ReactNode,
};

const Option = ({ className, icon, iconClassName, label, description, children }: Props) => {
    const IconComp = icon;
    return (
        <div className={cn('mb-8 flex w-full flex-none items-center gap-8', className)}>
            <div className="flex flex-1 basis-1/2 items-center gap-3">
                {IconComp ? <IconComp className={cn('size-6 text-fg', iconClassName)} /> : null}
                <div className="flex flex-col gap-1">
                    <div className="line-clamp-2 font-medium leading-6 text-fg">
                        {t(label)}
                    </div>
                    {
                        description ?
                            <div className="text-sm leading-5 text-fg-muted">
                                {t(description)}
                            </div>
                            :
                            null
                    }
                </div>
            </div>
            <div className="flex flex-1 basis-1/2 items-center justify-center">
                {children}
            </div>
        </div>
    );
};

export default Option;
