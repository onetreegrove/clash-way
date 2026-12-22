export interface DataUsageLog {
  id?: number
  timestamp: number
  sourceIP: string
  host: string
  outbound: string
  process: string
  upload: number
  download: number
}

const DB_NAME = 'clashparty_db'
const STORE_NAME = 'data_usage_logs'
const DB_VERSION = 2
const MAX_ROWS = 150000

export class DataUsageDB {
  private db: IDBDatabase | null = null

  async open(): Promise<IDBDatabase> {
    if (this.db) return this.db

    return new Promise((resolve, reject) => {
      const request = indexedDB.open(DB_NAME, DB_VERSION)

      request.onupgradeneeded = (event) => {
        const db = (event.target as IDBOpenDBRequest).result
        if (!db.objectStoreNames.contains(STORE_NAME)) {
          const store = db.createObjectStore(STORE_NAME, { keyPath: 'id', autoIncrement: true })
          store.createIndex('timestamp', 'timestamp', { unique: false })
          store.createIndex('sourceIP', 'sourceIP', { unique: false })
          store.createIndex('host', 'host', { unique: false })
          store.createIndex('outbound', 'outbound', { unique: false })
          store.createIndex('process', 'process', { unique: false })
        }
      }

      request.onsuccess = (event) => {
        const connection = (event.target as IDBOpenDBRequest).result
        this.db = connection
        connection.onversionchange = () => {
          connection.close()
          if (this.db === connection) this.db = null
        }
        resolve(this.db)
      }

      request.onerror = () => reject(request.error)
    })
  }

  async addLogs(logs: DataUsageLog[]): Promise<void> {
    if (logs.length === 0) return
    const db = await this.open()
    return new Promise((resolve, reject) => {
      const tx = db.transaction([STORE_NAME], 'readwrite')
      const store = tx.objectStore(STORE_NAME)
      logs.forEach((log) => store.add(log))
      tx.oncomplete = () => resolve()
      tx.onerror = () => reject(tx.error)
    })
  }

  async query(startTime: number, endTime: number): Promise<DataUsageLog[]> {
    const db = await this.open()
    return new Promise((resolve, reject) => {
      const tx = db.transaction([STORE_NAME], 'readonly')
      const index = tx.objectStore(STORE_NAME).index('timestamp')
      const request = index.getAll(IDBKeyRange.bound(startTime, endTime))
      request.onsuccess = () => resolve(request.result)
      request.onerror = () => reject(request.error)
    })
  }

  async clearAll(): Promise<void> {
    const db = await this.open()
    return new Promise((resolve, reject) => {
      const tx = db.transaction([STORE_NAME], 'readwrite')
      tx.objectStore(STORE_NAME).clear()
      tx.oncomplete = () => resolve()
      tx.onabort = () => reject(tx.error)
    })
  }

  async cleanup(beforeTime: number): Promise<void> {
    const db = await this.open()
    return new Promise((resolve, reject) => {
      const tx = db.transaction([STORE_NAME], 'readwrite')
      const store = tx.objectStore(STORE_NAME)
      tx.oncomplete = () => resolve()
      tx.onabort = () => reject(tx.error)
      const count = store.count()
      count.onsuccess = () => {
        let excess = count.result - MAX_ROWS
        const cursorRequest = store.index('timestamp').openKeyCursor()
        cursorRequest.onsuccess = () => {
          const cursor = cursorRequest.result
          if (cursor && (excess > 0 || Number(cursor.key) < beforeTime)) {
            store.delete(cursor.primaryKey)
            excess--
            cursor.continue()
          }
        }
      }
    })
  }
}

export const db = new DataUsageDB()
