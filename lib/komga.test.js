jest.mock('axios', () => ({
  get: jest.fn(),
  post: jest.fn(),
}));
jest.mock('./logger', () => ({
  info: jest.fn(),
  debug: jest.fn(),
  warn: jest.fn(),
  error: jest.fn(),
}));
jest.mock('./covers', () => ({
  getContextsWithoutCovers: jest.fn(),
}));
jest.mock('./command', () => ({
  getArchives: jest.fn(),
}));
jest.mock('./image', () => ({
  censorCovers: jest.fn(),
  SUPPORTED_FORMATS: ['jpg', 'png', 'webp'],
}));
jest.mock('./archiver', () => ({
  listArchiveContents: jest.fn(),
  extractFileFromArchive: jest.fn(),
}));
jest.mock('./files', () => ({
  moveFile: jest.fn(),
  removeEmptyDirs: jest.fn(),
  getTmpPath: jest.fn(),
}));

const axios = require('axios');
const { getContextsWithoutCovers } = require('./covers');
const { getArchives } = require('./command');
const { censorCovers } = require('./image');
const { listArchiveContents, extractFileFromArchive } = require('./archiver');
const { moveFile, getTmpPath } = require('./files');
const {
  getByTag,
  handleTaggedCovers,
  scanLibraries,
} = require('./komga');

const komgaConfig = {
  baseUrl: 'http://komga.local:25600',
  username: 'admin@example.com',
  password: 'secret',
  censorTag: ['censor'],
};

describe('getByTag', () => {
  test('uses POST /api/v1/series/list and POST /api/v1/books/list with fullTextSearch and size query param', async () => {
    const seriesItems = [
      { id: 's1', url: '/data/manga/SeriesA', metadata: { tags: ['censor'] } },
    ];
    const bookItems = [
      { id: 'b1', url: '/data/manga/SeriesB/vol1.cbz', metadata: { tags: ['censor-2'] } },
    ];

    axios.post
      .mockResolvedValueOnce({ data: { content: seriesItems } })
      .mockResolvedValueOnce({ data: { content: bookItems } });

    const result = await getByTag(komgaConfig, 'censor');

    expect(axios.get).not.toHaveBeenCalled();
    expect(axios.post).toHaveBeenCalledTimes(2);
    expect(axios.post).toHaveBeenNthCalledWith(
      1,
      'http://komga.local:25600/api/v1/series/list',
      { fullTextSearch: 'tag:censor' },
      {
        timeout: 2000,
        auth: {
          username: 'admin@example.com',
          password: 'secret',
        },
        params: {
          size: 1000,
        },
      },
    );
    expect(axios.post).toHaveBeenNthCalledWith(
      2,
      'http://komga.local:25600/api/v1/books/list',
      { fullTextSearch: 'tag:censor' },
      {
        timeout: 2000,
        auth: {
          username: 'admin@example.com',
          password: 'secret',
        },
        params: {
          size: 1000,
        },
      },
    );
    expect(result).toStrictEqual({
      series: seriesItems,
      books: bookItems,
    });
  });

  test('propagates errors from Komga list endpoints', async () => {
    axios.post.mockRejectedValueOnce(new Error('Network Error'));

    await expect(getByTag(komgaConfig, 'censor')).rejects.toThrow('Error: Network Error');
  });
});

describe('handleTaggedCovers', () => {
  test('fetches tagged series and books via POST list endpoints and processes covers', async () => {
    axios.post
      .mockResolvedValueOnce({
        data: {
          content: [
            {
              id: 's1',
              url: '/data/manga/SeriesA',
              metadata: { tags: ['censor'] },
            },
            {
              id: 's2',
              url: '/data/manga/SeriesNoMatch',
              metadata: { tags: ['other'] },
            },
          ],
        },
      })
      .mockResolvedValueOnce({
        data: {
          content: [
            {
              id: 'b1',
              url: '/data/manga/SeriesB/vol1.cbz',
              metadata: { tags: ['censor-2'] },
            },
          ],
        },
      });

    getArchives.mockResolvedValueOnce([
      {
        id: 's1',
        url: '/data/manga/SeriesA',
        censorTag: 'censor',
        coverOffset: 0,
        normalizedRoot: '/data/manga/SeriesA',
        archivePath: '/data/manga/SeriesA/vol1.cbz',
      },
    ]);
    getContextsWithoutCovers.mockImplementationOnce(async (archives) => archives);
    listArchiveContents
      .mockResolvedValueOnce(['001.jpg', '002.jpg'])
      .mockResolvedValueOnce(['001.jpg', '002.jpg']);
    getTmpPath.mockReturnValue({ fileDir: '/tmp/work' });
    extractFileFromArchive
      .mockResolvedValueOnce('/tmp/work/001.jpg')
      .mockResolvedValueOnce('/tmp/work/002.jpg');
    censorCovers.mockResolvedValue(undefined);
    moveFile.mockResolvedValue(undefined);

    const results = await handleTaggedCovers({
      defaults: { komga: komgaConfig },
    });

    expect(results.unsuccessful).toHaveLength(0);
    expect(results.successful).toHaveLength(2);
    expect(axios.post).toHaveBeenCalledWith(
      'http://komga.local:25600/api/v1/series/list',
      { fullTextSearch: 'tag:censor' },
      expect.objectContaining({ params: { size: 1000 } }),
    );
    expect(axios.post).toHaveBeenCalledWith(
      'http://komga.local:25600/api/v1/books/list',
      { fullTextSearch: 'tag:censor' },
      expect.objectContaining({ params: { size: 1000 } }),
    );
    expect(censorCovers).toHaveBeenCalledTimes(1);
    expect(extractFileFromArchive).toHaveBeenCalledWith(
      '001.jpg',
      '/data/manga/SeriesA/vol1.cbz',
      '/tmp/work',
    );
    expect(extractFileFromArchive).toHaveBeenCalledWith(
      '002.jpg',
      '/data/manga/SeriesB/vol1.cbz',
      '/tmp/work',
    );
  });
});

describe('scanLibraries', () => {
  test('lists libraries and triggers scan via non-deprecated v1 endpoints', async () => {
    axios.get.mockResolvedValueOnce({
      data: [
        { id: 'lib1', name: 'Manga', root: '/data/manga' },
        { id: 'lib2', name: 'Magazines', root: '/data/magazines' },
      ],
    });
    axios.post.mockResolvedValueOnce({});

    const results = await scanLibraries(
      [{ seriesRoot: '/data/manga/SeriesA' }],
      { defaults: { komga: komgaConfig } },
    );

    expect(results.unsuccessful).toHaveLength(0);
    expect(results.successful).toHaveLength(1);
    expect(axios.get).toHaveBeenCalledWith(
      'http://komga.local:25600/api/v1/libraries',
      {
        timeout: 2000,
        auth: {
          username: 'admin@example.com',
          password: 'secret',
        },
      },
    );
    expect(axios.post).toHaveBeenCalledWith(
      'http://komga.local:25600/api/v1/libraries/lib1/scan',
      null,
      {
        timeout: 2000,
        auth: {
          username: 'admin@example.com',
          password: 'secret',
        },
      },
    );
  });
});
