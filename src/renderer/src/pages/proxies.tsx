import { Avatar, Button, Card, CardBody, Chip } from '@heroui/react'
import BasePage from '@renderer/components/base/base-page'
import { useProfileConfig } from '@renderer/hooks/use-profile-config'
import { runMihomoBatch } from '@renderer/platform/mihomo-batch'
import { toast } from '@renderer/components/base/toast'
import { showErrorSync } from '@renderer/utils/error-display'
import { useAppConfig } from '@renderer/hooks/use-app-config'
import { mihomoChangeProxy, mihomoCloseAllConnections, mihomoProxyDelay } from '@renderer/utils/ipc'
import { CgDetailsLess, CgDetailsMore } from 'react-icons/cg'
import { TbCircleLetterD } from 'react-icons/tb'
import { FaLocationCrosshairs } from 'react-icons/fa6'
import { RxLetterCaseCapitalize } from 'react-icons/rx'
import { MdVisibilityOff, MdDoubleArrow, MdOutlineSpeed } from 'react-icons/md'
import { useEffect, useLayoutEffect, useMemo, useRef, useState, useCallback } from 'react'
import { GroupedVirtuoso, GroupedVirtuosoHandle } from 'react-virtuoso'
import ProxyItem from '@renderer/components/proxies/proxy-item'
import { IoIosArrowBack } from 'react-icons/io'
import { useGroups } from '@renderer/hooks/use-groups'
import CollapseInput from '@renderer/components/base/collapse-input'
import { includesIgnoreCase } from '@renderer/utils/includes'
import { useControledMihomoConfig } from '@renderer/hooks/use-controled-mihomo-config'
import { useTranslation } from 'react-i18next'

const GROUP_EXPAND_STATE_KEY = 'proxy_group_expand_state'

// 自定义 hook 用于管理展开状态
const useProxyState = (
  groups: IMihomoMixedGroup[]
): {
  virtuosoRef: React.RefObject<GroupedVirtuosoHandle | null>
  isOpen: boolean[]
  setIsOpen: React.Dispatch<React.SetStateAction<boolean[]>>
} => {
  const virtuosoRef = useRef<GroupedVirtuosoHandle | null>(null)

  // 初始化展开状态
  const [isOpen, setIsOpen] = useState<boolean[]>(() => {
    try {
      const savedState = localStorage.getItem(GROUP_EXPAND_STATE_KEY)
      if (savedState) {
        const parsed = JSON.parse(savedState)
        if (Array.isArray(parsed)) {
          return parsed
        }
      }
    } catch (error) {
      console.error('Failed to load group expand state:', error)
    }
    return []
  })

  if (groups.length !== isOpen.length) {
    setIsOpen(Array.from({ length: groups.length }, (_, i) => isOpen[i] ?? false))
  }

  // 保存展开状态
  useEffect(() => {
    if (isOpen.length > 0) {
      try {
        localStorage.setItem(GROUP_EXPAND_STATE_KEY, JSON.stringify(isOpen))
      } catch (error) {
        console.error('Failed to save group expand state:', error)
      }
    }
  }, [isOpen])

  return {
    virtuosoRef,
    isOpen,
    setIsOpen
  }
}

const Proxies: React.FC = () => {
  const { profileConfig } = useProfileConfig()
  const { groups } = useGroups()
  return <ProxyList key={groups ? 'profile:' + (profileConfig?.current ?? '') : 'offline'} />
}

const ProxyList: React.FC = () => {
  const { t } = useTranslation()
  const { controledMihomoConfig } = useControledMihomoConfig()
  const { mode = 'rule' } = controledMihomoConfig || {}
  const { groups = [], mutate } = useGroups()
  const { appConfig, patchAppConfig } = useAppConfig()
  const {
    proxyDisplayMode = 'simple',
    proxyDisplayOrder = 'default',
    autoCloseConnection = true,
    proxyCols = 'auto',
    delayTestConcurrency = 50
  } = appConfig || {}

  const [cols, setCols] = useState(1)
  const { virtuosoRef, isOpen, setIsOpen } = useProxyState(groups)
  const [delaying, setDelaying] = useState<Map<string, Set<string>>>(new Map())
  const requests = useRef(new Map<string, Set<string>>())
  const lifetime = useRef(new AbortController())
  useLayoutEffect(() => {
    const controller = new AbortController()
    lifetime.current = controller
    return () => controller.abort()
  }, [])

  const [locate, setLocate] = useState<string>()
  const [searchValue, setSearchValue] = useState<string[]>(Array(groups.length).fill(''))
  if (groups.length !== searchValue.length) {
    setSearchValue(Array(groups.length).fill(''))
  }

  // 代理列表排序
  const sortProxies = useCallback((proxies: (IMihomoProxy | IMihomoGroup)[], order: string) => {
    if (order === 'delay') {
      return [...proxies].sort((a, b) => {
        if (a.history.length === 0) return 1
        if (b.history.length === 0) return -1
        const aDelay = a.history[a.history.length - 1].delay
        const bDelay = b.history[b.history.length - 1].delay
        if (aDelay === 0) return 1
        if (bDelay === 0) return -1
        return aDelay - bDelay
      })
    }
    if (order === 'name') {
      return [...proxies].sort((a, b) => a.name.localeCompare(b.name))
    }
    return proxies
  }, [])

  // Collapsing a group hides its rows without changing the action targets.
  const allProxies = useMemo(
    () =>
      groups.map((group, index) => {
        const filtered = group.all.filter((proxy) => {
          if (!proxy || !includesIgnoreCase(proxy.name, searchValue[index] ?? '')) return false
          return (
            !appConfig?.hideUnavailableProxies ||
            'all' in proxy ||
            proxy.history.at(-1)?.delay !== 0
          )
        })
        return sortProxies(filtered, proxyDisplayOrder)
      }),
    [groups, proxyDisplayOrder, searchValue, sortProxies, appConfig?.hideUnavailableProxies]
  )

  const groupCounts = useMemo(
    () => allProxies.map((items, index) => (isOpen[index] ? Math.ceil(items.length / cols) : 0)),
    [allProxies, isOpen, cols]
  )

  const expand = useCallback(
    (index: number) => {
      setIsOpen((prev) => (prev[index] ? prev : prev.map((open, i) => open || i === index)))
    },
    [setIsOpen]
  )

  // Wait for Virtuoso to receive the expanded row counts before computing the offset.
  useEffect(() => {
    if (locate === undefined) return
    const frame = requestAnimationFrame(() => {
      const index = groups.findIndex((group) => group.name === locate)
      const position =
        allProxies[index]?.findIndex((proxy) => proxy.name === groups[index].now) ?? -1
      if (position < 0 || !isOpen[index]) {
        toast.info(t('proxies.locateUnavailable'))
      } else {
        const before = groupCounts.slice(0, index).reduce((sum, count) => sum + count, 0)
        virtuosoRef.current?.scrollToIndex({
          index: before + Math.floor(position / cols),
          align: 'start'
        })
      }
      setLocate(undefined)
    })
    return () => cancelAnimationFrame(frame)
  }, [locate, groups, allProxies, isOpen, groupCounts, cols, virtuosoRef, t])

  const onChangeProxy = useCallback(
    async (group: string, proxy: string): Promise<void> => {
      const { signal } = lifetime.current
      try {
        await mihomoChangeProxy(group, proxy)
      } catch (error) {
        if (!signal.aborted) showErrorSync(error, t('proxies.changeFailed'))
        return
      }
      // The controller emits groups-changed on success, even if closing connections fails.
      if (autoCloseConnection && !signal.aborted) {
        try {
          await mihomoCloseAllConnections()
        } catch (error) {
          showErrorSync(error, t('proxies.closeFailed'))
        }
      }
    },
    [autoCloseConnection, t]
  )

  const onDelay = useCallback(
    async (index: number, single?: string): Promise<void> => {
      const group = groups[index]
      const pending = requests.current.get(group.name)
      if (pending && (!single || pending.has(single))) return
      if (!single) expand(index)
      const names = single ? [single] : allProxies[index].map((proxy) => proxy.name)
      if (!names.length) {
        toast.info(t('proxies.noTargets'))
        return
      }
      const { signal } = lifetime.current
      const active = requests.current
      active.set(group.name, new Set([...(pending ?? []), ...names]))
      setDelaying(new Map(active))
      try {
        const { failed, firstError } = await runMihomoBatch(
          names,
          delayTestConcurrency || 50,
          async (name) => {
            const result = await mihomoProxyDelay(name, group.testUrl)
            if (!result.delay) throw new Error(result.message || t('proxies.delay.timeout'))
          },
          signal
        )
        if (signal.aborted) return
        if (failed) {
          showErrorSync(firstError, t('proxies.delayFailed', { failed, total: names.length }))
        }
        // Read authoritative history. Never append a late result to a group at a reused index.
        await mutate()
      } catch (error) {
        if (!signal.aborted) showErrorSync(error, t('proxies.refreshFailed'))
      } finally {
        if (!signal.aborted) {
          const remaining = new Set(active.get(group.name))
          names.forEach((name) => remaining.delete(name))
          if (remaining.size) active.set(group.name, remaining)
          else active.delete(group.name)
          setDelaying(new Map(active))
        }
      }
    },
    [groups, expand, allProxies, delayTestConcurrency, mutate, t]
  )

  const calcCols = useCallback((): number => {
    if (proxyCols !== 'auto') {
      return parseInt(proxyCols)
    }
    if (window.matchMedia('(min-width: 1536px)').matches) return 5
    if (window.matchMedia('(min-width: 1280px)').matches) return 4
    if (window.matchMedia('(min-width: 1024px)').matches) return 3
    return 2
  }, [proxyCols])

  useEffect(() => {
    const handleResize = (): void => {
      setCols(calcCols())
    }

    handleResize() // 初始化
    window.addEventListener('resize', handleResize)

    return (): void => {
      window.removeEventListener('resize', handleResize)
    }
  }, [calcCols])

  const renderGroupContent = useCallback(
    (index: number) => {
      return groups[index] ? (
        <div
          className={`w-full pt-2 ${index === groupCounts.length - 1 && !isOpen[index] ? 'pb-2' : ''} px-2`}
        >
          <Card
            as="div"
            isPressable
            fullWidth
            onPress={() => {
              setIsOpen((prev) => {
                const newOpen = [...prev]
                newOpen[index] = !prev[index]
                return newOpen
              })
            }}
          >
            <CardBody className="w-full h-14">
              <div className="flex justify-between h-full gap-3">
                <div className="flex min-w-0 h-full text-ellipsis overflow-hidden whitespace-nowrap">
                  {groups[index].icon ? (
                    <Avatar
                      className="bg-transparent mr-2 shrink-0"
                      size="sm"
                      radius="sm"
                      src={
                        groups[index].icon.startsWith('<svg')
                          ? `data:image/svg+xml;utf8,${groups[index].icon}`
                          : localStorage.getItem(groups[index].icon) || groups[index].icon
                      }
                    />
                  ) : null}
                  <div className="flex min-w-0 flex-col h-full">
                    <div className="text-ellipsis overflow-hidden whitespace-nowrap leading-tight text-md flex-5 flex items-center">
                      <span title={groups[index].name} className="flag-emoji inline-block truncate">
                        {groups[index].name}
                      </span>
                    </div>
                    <div className="text-ellipsis overflow-hidden whitespace-nowrap text-[10px] text-foreground-500 leading-tight flex-3 flex items-center">
                      <span>{groups[index].type}</span>
                      <span
                        title={groups[index].now}
                        className="flag-emoji ml-1 inline-block truncate"
                      >
                        {groups[index].now}
                      </span>
                    </div>
                  </div>
                </div>
                <div className="flex items-center">
                  <div
                    className="flex items-center"
                    onClick={(e) => e.stopPropagation()}
                    onPointerDown={(e) => e.stopPropagation()}
                    onKeyDown={(e) => e.stopPropagation()}
                  >
                    {proxyDisplayMode === 'full' && (
                      <Chip size="sm" className="my-1 mr-2">
                        {groups[index].all.length}
                      </Chip>
                    )}
                    <CollapseInput
                      title={t('proxies.search.placeholder')}
                      value={searchValue[index]}
                      onValueChange={(v) => {
                        setSearchValue((prev) => {
                          const newSearchValue = [...prev]
                          newSearchValue[index] = v
                          return newSearchValue
                        })
                      }}
                    />
                    <Button
                      title={t('proxies.locate')}
                      variant="light"
                      size="sm"
                      isIconOnly
                      onPress={() => {
                        expand(index)
                        if (
                          searchValue[index] &&
                          !allProxies[index].some((p) => p.name === groups[index].now)
                        ) {
                          setSearchValue((prev) =>
                            prev.map((value, i) => (i === index ? '' : value))
                          )
                        }
                        setLocate(groups[index].name)
                      }}
                    >
                      <FaLocationCrosshairs className="text-lg text-foreground-500" />
                    </Button>
                    <Button
                      title={t('proxies.delay.test')}
                      variant="light"
                      isLoading={delaying.has(groups[index].name)}
                      size="sm"
                      isIconOnly
                      onPress={() => {
                        void onDelay(index)
                      }}
                    >
                      <MdOutlineSpeed className="text-lg text-foreground-500" />
                    </Button>
                  </div>
                  <IoIosArrowBack
                    className={`transition duration-200 ml-2 h-8 text-lg text-foreground-500 ${isOpen[index] ? '-rotate-90' : ''}`}
                  />
                </div>
              </div>
            </CardBody>
          </Card>
        </div>
      ) : (
        <div>Never See This</div>
      )
    },
    [
      groups,
      groupCounts,
      isOpen,
      proxyDisplayMode,
      t,
      searchValue,
      delaying,
      setIsOpen,
      allProxies,
      expand,
      onDelay
    ]
  )

  const renderItemContent = useCallback(
    (index: number, groupIndex: number) => {
      let innerIndex = index
      groupCounts.slice(0, groupIndex).forEach((count) => {
        innerIndex -= count
      })
      return allProxies[groupIndex] ? (
        <div
          style={
            proxyCols !== 'auto'
              ? { gridTemplateColumns: `repeat(${proxyCols}, minmax(0, 1fr))` }
              : {}
          }
          className={`grid ${proxyCols === 'auto' ? 'sm:grid-cols-2 md:grid-cols-2 lg:grid-cols-3 xl:grid-cols-4 2xl:grid-cols-5' : ''} ${groupIndex === groupCounts.length - 1 && innerIndex === groupCounts[groupIndex] - 1 ? 'pb-2' : ''} gap-2 pt-2 mx-2`}
        >
          {Array.from({ length: cols }).map((_, i) => {
            const proxy = allProxies[groupIndex][innerIndex * cols + i]
            if (!proxy) return null
            const group = groups[groupIndex]
            return (
              <ProxyItem
                key={proxy.name}
                onProxyDelay={onDelay}
                groupIndex={groupIndex}
                onSelect={onChangeProxy}
                proxy={proxy}
                group={group}
                proxyDisplayMode={proxyDisplayMode}
                selected={proxy.name === group.now}
                isGroupTesting={delaying.get(group.name)?.has(proxy.name)}
              />
            )
          })}
        </div>
      ) : (
        <div>Never See This</div>
      )
    },
    [
      groupCounts,
      allProxies,
      proxyCols,
      cols,
      groups,
      proxyDisplayMode,
      delaying,
      onDelay,
      onChangeProxy
    ]
  )

  return (
    <BasePage
      title={t('proxies.title')}
      header={
        <>
          <Button
            size="sm"
            isIconOnly
            variant="light"
            className="app-nodrag"
            onPress={() => {
              patchAppConfig({
                hideUnavailableProxies: !appConfig?.hideUnavailableProxies
              })
            }}
          >
            <MdVisibilityOff
              className={`text-lg ${appConfig?.hideUnavailableProxies ? 'text-warning' : 'text-foreground-500'}`}
              title={
                appConfig?.hideUnavailableProxies
                  ? t('proxies.hideUnavailable.enabled')
                  : t('proxies.hideUnavailable.disabled')
              }
            />
          </Button>
          <Button
            size="sm"
            isIconOnly
            variant="light"
            className="app-nodrag"
            onPress={() => {
              patchAppConfig({
                proxyDisplayOrder:
                  proxyDisplayOrder === 'default'
                    ? 'delay'
                    : proxyDisplayOrder === 'delay'
                      ? 'name'
                      : 'default'
              })
            }}
          >
            {proxyDisplayOrder === 'default' ? (
              <TbCircleLetterD className="text-lg" title={t('proxies.order.default')} />
            ) : proxyDisplayOrder === 'delay' ? (
              <MdOutlineSpeed className="text-lg" title={t('proxies.order.delay')} />
            ) : (
              <RxLetterCaseCapitalize className="text-lg" title={t('proxies.order.name')} />
            )}
          </Button>
          <Button
            size="sm"
            isIconOnly
            variant="light"
            className="app-nodrag"
            onPress={() => {
              patchAppConfig({
                proxyDisplayMode: proxyDisplayMode === 'simple' ? 'full' : 'simple'
              })
            }}
          >
            {proxyDisplayMode === 'full' ? (
              <CgDetailsMore className="text-lg" title={t('proxies.mode.full')} />
            ) : (
              <CgDetailsLess className="text-lg" title={t('proxies.mode.simple')} />
            )}
          </Button>
        </>
      }
    >
      {mode === 'direct' ? (
        <div className="h-full w-full flex justify-center items-center">
          <div className="flex flex-col items-center">
            <MdDoubleArrow className="text-foreground-500 text-[100px]" />
            <h2 className="text-foreground-500 text-[20px]">{t('proxies.mode.direct')}</h2>
          </div>
        </div>
      ) : (
        <div className="h-[calc(100vh-50px)]">
          <GroupedVirtuoso
            ref={virtuosoRef}
            groupCounts={groupCounts}
            defaultItemHeight={80}
            increaseViewportBy={{ top: 150, bottom: 150 }}
            overscan={200}
            computeItemKey={(index, groupIndex) => `${groupIndex}-${index}`}
            groupContent={renderGroupContent}
            itemContent={renderItemContent}
          />
        </div>
      )}
    </BasePage>
  )
}

export default Proxies
