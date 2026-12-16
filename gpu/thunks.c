// Written by gen.py from vk.xml; do not edit.

static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceFeatures(VkPhysicalDevice physicalDevice, VkPhysicalDeviceFeatures* pFeatures) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pFeatures)}; host_call(FN(physicalDevice, 3), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceFormatProperties(VkPhysicalDevice physicalDevice, VkFormat format, VkFormatProperties* pFormatProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(format), (uint64_t)(pFormatProperties)}; host_call(FN(physicalDevice, 4), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceImageFormatProperties(VkPhysicalDevice physicalDevice, VkFormat format, VkImageType type, VkImageTiling tiling, VkImageUsageFlags usage, VkImageCreateFlags flags, VkImageFormatProperties* pImageFormatProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(format), (uint64_t)(type), (uint64_t)(tiling), (uint64_t)(usage), (uint64_t)(flags), (uint64_t)(pImageFormatProperties)}; return (VkResult)host_call(FN(physicalDevice, 5), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceProperties(VkPhysicalDevice physicalDevice, VkPhysicalDeviceProperties* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pProperties)}; host_call(FN(physicalDevice, 6), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceQueueFamilyProperties(VkPhysicalDevice physicalDevice, uint32_t* pQueueFamilyPropertyCount, VkQueueFamilyProperties* pQueueFamilyProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pQueueFamilyPropertyCount), (uint64_t)(pQueueFamilyProperties)}; host_call(FN(physicalDevice, 7), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceMemoryProperties(VkPhysicalDevice physicalDevice, VkPhysicalDeviceMemoryProperties* pMemoryProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pMemoryProperties)}; host_call(FN(physicalDevice, 8), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkDeviceWaitIdle(VkDevice device) { uint64_t a[16] = {real(device)}; return (VkResult)host_call(FN(device, 20), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkAllocateMemory(VkDevice device, const VkMemoryAllocateInfo* pAllocateInfo, const VkAllocationCallbacks* pAllocator, VkDeviceMemory* pMemory) { uint64_t a[16] = {real(device), (uint64_t)(pAllocateInfo), 0, (uint64_t)(pMemory)}; return (VkResult)host_call(FN(device, 21), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkFreeMemory(VkDevice device, VkDeviceMemory memory, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(memory), 0}; host_call(FN(device, 22), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkMapMemory(VkDevice device, VkDeviceMemory memory, VkDeviceSize offset, VkDeviceSize size, VkMemoryMapFlags flags, void** ppData) { uint64_t a[16] = {real(device), (uint64_t)(memory), (uint64_t)(offset), (uint64_t)(size), (uint64_t)(flags), (uint64_t)(ppData)}; return (VkResult)host_call(FN(device, 23), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkUnmapMemory(VkDevice device, VkDeviceMemory memory) { uint64_t a[16] = {real(device), (uint64_t)(memory)}; host_call(FN(device, 24), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkFlushMappedMemoryRanges(VkDevice device, uint32_t memoryRangeCount, const VkMappedMemoryRange* pMemoryRanges) { uint64_t a[16] = {real(device), (uint64_t)(memoryRangeCount), (uint64_t)(pMemoryRanges)}; return (VkResult)host_call(FN(device, 25), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkInvalidateMappedMemoryRanges(VkDevice device, uint32_t memoryRangeCount, const VkMappedMemoryRange* pMemoryRanges) { uint64_t a[16] = {real(device), (uint64_t)(memoryRangeCount), (uint64_t)(pMemoryRanges)}; return (VkResult)host_call(FN(device, 26), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceMemoryCommitment(VkDevice device, VkDeviceMemory memory, VkDeviceSize* pCommittedMemoryInBytes) { uint64_t a[16] = {real(device), (uint64_t)(memory), (uint64_t)(pCommittedMemoryInBytes)}; host_call(FN(device, 27), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBindBufferMemory(VkDevice device, VkBuffer buffer, VkDeviceMemory memory, VkDeviceSize memoryOffset) { uint64_t a[16] = {real(device), (uint64_t)(buffer), (uint64_t)(memory), (uint64_t)(memoryOffset)}; return (VkResult)host_call(FN(device, 28), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBindImageMemory(VkDevice device, VkImage image, VkDeviceMemory memory, VkDeviceSize memoryOffset) { uint64_t a[16] = {real(device), (uint64_t)(image), (uint64_t)(memory), (uint64_t)(memoryOffset)}; return (VkResult)host_call(FN(device, 29), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetBufferMemoryRequirements(VkDevice device, VkBuffer buffer, VkMemoryRequirements* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(buffer), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 30), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetImageMemoryRequirements(VkDevice device, VkImage image, VkMemoryRequirements* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(image), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 31), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetImageSparseMemoryRequirements(VkDevice device, VkImage image, uint32_t* pSparseMemoryRequirementCount, VkSparseImageMemoryRequirements* pSparseMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(image), (uint64_t)(pSparseMemoryRequirementCount), (uint64_t)(pSparseMemoryRequirements)}; host_call(FN(device, 32), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceSparseImageFormatProperties(VkPhysicalDevice physicalDevice, VkFormat format, VkImageType type, VkSampleCountFlagBits samples, VkImageUsageFlags usage, VkImageTiling tiling, uint32_t* pPropertyCount, VkSparseImageFormatProperties* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(format), (uint64_t)(type), (uint64_t)(samples), (uint64_t)(usage), (uint64_t)(tiling), (uint64_t)(pPropertyCount), (uint64_t)(pProperties)}; host_call(FN(physicalDevice, 33), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateFence(VkDevice device, const VkFenceCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkFence* pFence) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pFence)}; return (VkResult)host_call(FN(device, 35), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyFence(VkDevice device, VkFence fence, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(fence), 0}; host_call(FN(device, 36), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkResetFences(VkDevice device, uint32_t fenceCount, const VkFence* pFences) { uint64_t a[16] = {real(device), (uint64_t)(fenceCount), (uint64_t)(pFences)}; return (VkResult)host_call(FN(device, 37), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetFenceStatus(VkDevice device, VkFence fence) { uint64_t a[16] = {real(device), (uint64_t)(fence)}; return (VkResult)host_call(FN(device, 38), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkWaitForFences(VkDevice device, uint32_t fenceCount, const VkFence* pFences, VkBool32 waitAll, uint64_t timeout) { uint64_t a[16] = {real(device), (uint64_t)(fenceCount), (uint64_t)(pFences), (uint64_t)(waitAll), (uint64_t)(timeout)}; return (VkResult)host_call(FN(device, 39), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateSemaphore(VkDevice device, const VkSemaphoreCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkSemaphore* pSemaphore) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pSemaphore)}; return (VkResult)host_call(FN(device, 40), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroySemaphore(VkDevice device, VkSemaphore semaphore, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(semaphore), 0}; host_call(FN(device, 41), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateQueryPool(VkDevice device, const VkQueryPoolCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkQueryPool* pQueryPool) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pQueryPool)}; return (VkResult)host_call(FN(device, 42), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyQueryPool(VkDevice device, VkQueryPool queryPool, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(queryPool), 0}; host_call(FN(device, 43), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetQueryPoolResults(VkDevice device, VkQueryPool queryPool, uint32_t firstQuery, uint32_t queryCount, size_t dataSize, void* pData, VkDeviceSize stride, VkQueryResultFlags flags) { uint64_t a[16] = {real(device), (uint64_t)(queryPool), (uint64_t)(firstQuery), (uint64_t)(queryCount), (uint64_t)(dataSize), (uint64_t)(pData), (uint64_t)(stride), (uint64_t)(flags)}; return (VkResult)host_call(FN(device, 44), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateBuffer(VkDevice device, const VkBufferCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkBuffer* pBuffer) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pBuffer)}; return (VkResult)host_call(FN(device, 45), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyBuffer(VkDevice device, VkBuffer buffer, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(buffer), 0}; host_call(FN(device, 46), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateImage(VkDevice device, const VkImageCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkImage* pImage) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pImage)}; return (VkResult)host_call(FN(device, 47), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyImage(VkDevice device, VkImage image, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(image), 0}; host_call(FN(device, 48), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetImageSubresourceLayout(VkDevice device, VkImage image, const VkImageSubresource* pSubresource, VkSubresourceLayout* pLayout) { uint64_t a[16] = {real(device), (uint64_t)(image), (uint64_t)(pSubresource), (uint64_t)(pLayout)}; host_call(FN(device, 49), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateImageView(VkDevice device, const VkImageViewCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkImageView* pView) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pView)}; return (VkResult)host_call(FN(device, 50), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyImageView(VkDevice device, VkImageView imageView, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(imageView), 0}; host_call(FN(device, 51), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateCommandPool(VkDevice device, const VkCommandPoolCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkCommandPool* pCommandPool) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pCommandPool)}; return (VkResult)host_call(FN(device, 52), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkResetCommandPool(VkDevice device, VkCommandPool commandPool, VkCommandPoolResetFlags flags) { uint64_t a[16] = {real(device), (uint64_t)(commandPool), (uint64_t)(flags)}; return (VkResult)host_call(FN(device, 54), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBeginCommandBuffer(VkCommandBuffer commandBuffer, const VkCommandBufferBeginInfo* pBeginInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pBeginInfo)}; return (VkResult)host_call(FN(commandBuffer, 57), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkEndCommandBuffer(VkCommandBuffer commandBuffer) { uint64_t a[16] = {real(commandBuffer)}; return (VkResult)host_call(FN(commandBuffer, 58), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkResetCommandBuffer(VkCommandBuffer commandBuffer, VkCommandBufferResetFlags flags) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(flags)}; return (VkResult)host_call(FN(commandBuffer, 59), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyBuffer(VkCommandBuffer commandBuffer, VkBuffer srcBuffer, VkBuffer dstBuffer, uint32_t regionCount, const VkBufferCopy* pRegions) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(srcBuffer), (uint64_t)(dstBuffer), (uint64_t)(regionCount), (uint64_t)(pRegions)}; host_call(FN(commandBuffer, 60), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyImage(VkCommandBuffer commandBuffer, VkImage srcImage, VkImageLayout srcImageLayout, VkImage dstImage, VkImageLayout dstImageLayout, uint32_t regionCount, const VkImageCopy* pRegions) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(srcImage), (uint64_t)(srcImageLayout), (uint64_t)(dstImage), (uint64_t)(dstImageLayout), (uint64_t)(regionCount), (uint64_t)(pRegions)}; host_call(FN(commandBuffer, 61), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyBufferToImage(VkCommandBuffer commandBuffer, VkBuffer srcBuffer, VkImage dstImage, VkImageLayout dstImageLayout, uint32_t regionCount, const VkBufferImageCopy* pRegions) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(srcBuffer), (uint64_t)(dstImage), (uint64_t)(dstImageLayout), (uint64_t)(regionCount), (uint64_t)(pRegions)}; host_call(FN(commandBuffer, 62), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyImageToBuffer(VkCommandBuffer commandBuffer, VkImage srcImage, VkImageLayout srcImageLayout, VkBuffer dstBuffer, uint32_t regionCount, const VkBufferImageCopy* pRegions) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(srcImage), (uint64_t)(srcImageLayout), (uint64_t)(dstBuffer), (uint64_t)(regionCount), (uint64_t)(pRegions)}; host_call(FN(commandBuffer, 63), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdUpdateBuffer(VkCommandBuffer commandBuffer, VkBuffer dstBuffer, VkDeviceSize dstOffset, VkDeviceSize dataSize, const void* pData) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(dstBuffer), (uint64_t)(dstOffset), (uint64_t)(dataSize), (uint64_t)(pData)}; host_call(FN(commandBuffer, 64), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdFillBuffer(VkCommandBuffer commandBuffer, VkBuffer dstBuffer, VkDeviceSize dstOffset, VkDeviceSize size, uint32_t data) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(dstBuffer), (uint64_t)(dstOffset), (uint64_t)(size), (uint64_t)(data)}; host_call(FN(commandBuffer, 65), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPipelineBarrier(VkCommandBuffer commandBuffer, VkPipelineStageFlags srcStageMask, VkPipelineStageFlags dstStageMask, VkDependencyFlags dependencyFlags, uint32_t memoryBarrierCount, const VkMemoryBarrier* pMemoryBarriers, uint32_t bufferMemoryBarrierCount, const VkBufferMemoryBarrier* pBufferMemoryBarriers, uint32_t imageMemoryBarrierCount, const VkImageMemoryBarrier* pImageMemoryBarriers) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(srcStageMask), (uint64_t)(dstStageMask), (uint64_t)(dependencyFlags), (uint64_t)(memoryBarrierCount), (uint64_t)(pMemoryBarriers), (uint64_t)(bufferMemoryBarrierCount), (uint64_t)(pBufferMemoryBarriers), (uint64_t)(imageMemoryBarrierCount), (uint64_t)(pImageMemoryBarriers)}; host_call(FN(commandBuffer, 66), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginQuery(VkCommandBuffer commandBuffer, VkQueryPool queryPool, uint32_t query, VkQueryControlFlags flags) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(queryPool), (uint64_t)(query), (uint64_t)(flags)}; host_call(FN(commandBuffer, 67), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndQuery(VkCommandBuffer commandBuffer, VkQueryPool queryPool, uint32_t query) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(queryPool), (uint64_t)(query)}; host_call(FN(commandBuffer, 68), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdResetQueryPool(VkCommandBuffer commandBuffer, VkQueryPool queryPool, uint32_t firstQuery, uint32_t queryCount) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(queryPool), (uint64_t)(firstQuery), (uint64_t)(queryCount)}; host_call(FN(commandBuffer, 69), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWriteTimestamp(VkCommandBuffer commandBuffer, VkPipelineStageFlagBits pipelineStage, VkQueryPool queryPool, uint32_t query) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pipelineStage), (uint64_t)(queryPool), (uint64_t)(query)}; host_call(FN(commandBuffer, 70), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyQueryPoolResults(VkCommandBuffer commandBuffer, VkQueryPool queryPool, uint32_t firstQuery, uint32_t queryCount, VkBuffer dstBuffer, VkDeviceSize dstOffset, VkDeviceSize stride, VkQueryResultFlags flags) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(queryPool), (uint64_t)(firstQuery), (uint64_t)(queryCount), (uint64_t)(dstBuffer), (uint64_t)(dstOffset), (uint64_t)(stride), (uint64_t)(flags)}; host_call(FN(commandBuffer, 71), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateEvent(VkDevice device, const VkEventCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkEvent* pEvent) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pEvent)}; return (VkResult)host_call(FN(device, 73), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyEvent(VkDevice device, VkEvent event, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(event), 0}; host_call(FN(device, 74), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetEventStatus(VkDevice device, VkEvent event) { uint64_t a[16] = {real(device), (uint64_t)(event)}; return (VkResult)host_call(FN(device, 75), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkSetEvent(VkDevice device, VkEvent event) { uint64_t a[16] = {real(device), (uint64_t)(event)}; return (VkResult)host_call(FN(device, 76), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkResetEvent(VkDevice device, VkEvent event) { uint64_t a[16] = {real(device), (uint64_t)(event)}; return (VkResult)host_call(FN(device, 77), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateBufferView(VkDevice device, const VkBufferViewCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkBufferView* pView) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pView)}; return (VkResult)host_call(FN(device, 78), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyBufferView(VkDevice device, VkBufferView bufferView, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(bufferView), 0}; host_call(FN(device, 79), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateShaderModule(VkDevice device, const VkShaderModuleCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkShaderModule* pShaderModule) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pShaderModule)}; return (VkResult)host_call(FN(device, 80), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyShaderModule(VkDevice device, VkShaderModule shaderModule, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(shaderModule), 0}; host_call(FN(device, 81), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreatePipelineCache(VkDevice device, const VkPipelineCacheCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkPipelineCache* pPipelineCache) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pPipelineCache)}; return (VkResult)host_call(FN(device, 82), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyPipelineCache(VkDevice device, VkPipelineCache pipelineCache, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(pipelineCache), 0}; host_call(FN(device, 83), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPipelineCacheData(VkDevice device, VkPipelineCache pipelineCache, size_t* pDataSize, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pipelineCache), (uint64_t)(pDataSize), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 84), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkMergePipelineCaches(VkDevice device, VkPipelineCache dstCache, uint32_t srcCacheCount, const VkPipelineCache* pSrcCaches) { uint64_t a[16] = {real(device), (uint64_t)(dstCache), (uint64_t)(srcCacheCount), (uint64_t)(pSrcCaches)}; return (VkResult)host_call(FN(device, 85), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateComputePipelines(VkDevice device, VkPipelineCache pipelineCache, uint32_t createInfoCount, const VkComputePipelineCreateInfo* pCreateInfos, const VkAllocationCallbacks* pAllocator, VkPipeline* pPipelines) { uint64_t a[16] = {real(device), (uint64_t)(pipelineCache), (uint64_t)(createInfoCount), (uint64_t)(pCreateInfos), 0, (uint64_t)(pPipelines)}; return (VkResult)host_call(FN(device, 86), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyPipeline(VkDevice device, VkPipeline pipeline, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(pipeline), 0}; host_call(FN(device, 87), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreatePipelineLayout(VkDevice device, const VkPipelineLayoutCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkPipelineLayout* pPipelineLayout) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pPipelineLayout)}; return (VkResult)host_call(FN(device, 88), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyPipelineLayout(VkDevice device, VkPipelineLayout pipelineLayout, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(pipelineLayout), 0}; host_call(FN(device, 89), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateSampler(VkDevice device, const VkSamplerCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkSampler* pSampler) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pSampler)}; return (VkResult)host_call(FN(device, 90), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroySampler(VkDevice device, VkSampler sampler, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(sampler), 0}; host_call(FN(device, 91), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateDescriptorSetLayout(VkDevice device, const VkDescriptorSetLayoutCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkDescriptorSetLayout* pSetLayout) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pSetLayout)}; return (VkResult)host_call(FN(device, 92), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyDescriptorSetLayout(VkDevice device, VkDescriptorSetLayout descriptorSetLayout, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(descriptorSetLayout), 0}; host_call(FN(device, 93), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateDescriptorPool(VkDevice device, const VkDescriptorPoolCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkDescriptorPool* pDescriptorPool) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pDescriptorPool)}; return (VkResult)host_call(FN(device, 94), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyDescriptorPool(VkDevice device, VkDescriptorPool descriptorPool, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(descriptorPool), 0}; host_call(FN(device, 95), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkResetDescriptorPool(VkDevice device, VkDescriptorPool descriptorPool, VkDescriptorPoolResetFlags flags) { uint64_t a[16] = {real(device), (uint64_t)(descriptorPool), (uint64_t)(flags)}; return (VkResult)host_call(FN(device, 96), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkAllocateDescriptorSets(VkDevice device, const VkDescriptorSetAllocateInfo* pAllocateInfo, VkDescriptorSet* pDescriptorSets) { uint64_t a[16] = {real(device), (uint64_t)(pAllocateInfo), (uint64_t)(pDescriptorSets)}; return (VkResult)host_call(FN(device, 97), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkFreeDescriptorSets(VkDevice device, VkDescriptorPool descriptorPool, uint32_t descriptorSetCount, const VkDescriptorSet* pDescriptorSets) { uint64_t a[16] = {real(device), (uint64_t)(descriptorPool), (uint64_t)(descriptorSetCount), (uint64_t)(pDescriptorSets)}; return (VkResult)host_call(FN(device, 98), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkUpdateDescriptorSets(VkDevice device, uint32_t descriptorWriteCount, const VkWriteDescriptorSet* pDescriptorWrites, uint32_t descriptorCopyCount, const VkCopyDescriptorSet* pDescriptorCopies) { uint64_t a[16] = {real(device), (uint64_t)(descriptorWriteCount), (uint64_t)(pDescriptorWrites), (uint64_t)(descriptorCopyCount), (uint64_t)(pDescriptorCopies)}; host_call(FN(device, 99), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindPipeline(VkCommandBuffer commandBuffer, VkPipelineBindPoint pipelineBindPoint, VkPipeline pipeline) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pipelineBindPoint), (uint64_t)(pipeline)}; host_call(FN(commandBuffer, 100), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindDescriptorSets(VkCommandBuffer commandBuffer, VkPipelineBindPoint pipelineBindPoint, VkPipelineLayout layout, uint32_t firstSet, uint32_t descriptorSetCount, const VkDescriptorSet* pDescriptorSets, uint32_t dynamicOffsetCount, const uint32_t* pDynamicOffsets) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pipelineBindPoint), (uint64_t)(layout), (uint64_t)(firstSet), (uint64_t)(descriptorSetCount), (uint64_t)(pDescriptorSets), (uint64_t)(dynamicOffsetCount), (uint64_t)(pDynamicOffsets)}; host_call(FN(commandBuffer, 101), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdClearColorImage(VkCommandBuffer commandBuffer, VkImage image, VkImageLayout imageLayout, const VkClearColorValue* pColor, uint32_t rangeCount, const VkImageSubresourceRange* pRanges) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(image), (uint64_t)(imageLayout), (uint64_t)(pColor), (uint64_t)(rangeCount), (uint64_t)(pRanges)}; host_call(FN(commandBuffer, 102), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDispatch(VkCommandBuffer commandBuffer, uint32_t groupCountX, uint32_t groupCountY, uint32_t groupCountZ) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(groupCountX), (uint64_t)(groupCountY), (uint64_t)(groupCountZ)}; host_call(FN(commandBuffer, 103), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDispatchIndirect(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset)}; host_call(FN(commandBuffer, 104), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetEvent(VkCommandBuffer commandBuffer, VkEvent event, VkPipelineStageFlags stageMask) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(event), (uint64_t)(stageMask)}; host_call(FN(commandBuffer, 105), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdResetEvent(VkCommandBuffer commandBuffer, VkEvent event, VkPipelineStageFlags stageMask) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(event), (uint64_t)(stageMask)}; host_call(FN(commandBuffer, 106), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWaitEvents(VkCommandBuffer commandBuffer, uint32_t eventCount, const VkEvent* pEvents, VkPipelineStageFlags srcStageMask, VkPipelineStageFlags dstStageMask, uint32_t memoryBarrierCount, const VkMemoryBarrier* pMemoryBarriers, uint32_t bufferMemoryBarrierCount, const VkBufferMemoryBarrier* pBufferMemoryBarriers, uint32_t imageMemoryBarrierCount, const VkImageMemoryBarrier* pImageMemoryBarriers) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(eventCount), (uint64_t)(pEvents), (uint64_t)(srcStageMask), (uint64_t)(dstStageMask), (uint64_t)(memoryBarrierCount), (uint64_t)(pMemoryBarriers), (uint64_t)(bufferMemoryBarrierCount), (uint64_t)(pBufferMemoryBarriers), (uint64_t)(imageMemoryBarrierCount), (uint64_t)(pImageMemoryBarriers)}; host_call(FN(commandBuffer, 107), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushConstants(VkCommandBuffer commandBuffer, VkPipelineLayout layout, VkShaderStageFlags stageFlags, uint32_t offset, uint32_t size, const void* pValues) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(layout), (uint64_t)(stageFlags), (uint64_t)(offset), (uint64_t)(size), (uint64_t)(pValues)}; host_call(FN(commandBuffer, 108), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateGraphicsPipelines(VkDevice device, VkPipelineCache pipelineCache, uint32_t createInfoCount, const VkGraphicsPipelineCreateInfo* pCreateInfos, const VkAllocationCallbacks* pAllocator, VkPipeline* pPipelines) { uint64_t a[16] = {real(device), (uint64_t)(pipelineCache), (uint64_t)(createInfoCount), (uint64_t)(pCreateInfos), 0, (uint64_t)(pPipelines)}; return (VkResult)host_call(FN(device, 109), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateFramebuffer(VkDevice device, const VkFramebufferCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkFramebuffer* pFramebuffer) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pFramebuffer)}; return (VkResult)host_call(FN(device, 110), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyFramebuffer(VkDevice device, VkFramebuffer framebuffer, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(framebuffer), 0}; host_call(FN(device, 111), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateRenderPass(VkDevice device, const VkRenderPassCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkRenderPass* pRenderPass) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pRenderPass)}; return (VkResult)host_call(FN(device, 112), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyRenderPass(VkDevice device, VkRenderPass renderPass, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(renderPass), 0}; host_call(FN(device, 113), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetRenderAreaGranularity(VkDevice device, VkRenderPass renderPass, VkExtent2D* pGranularity) { uint64_t a[16] = {real(device), (uint64_t)(renderPass), (uint64_t)(pGranularity)}; host_call(FN(device, 114), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetViewport(VkCommandBuffer commandBuffer, uint32_t firstViewport, uint32_t viewportCount, const VkViewport* pViewports) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstViewport), (uint64_t)(viewportCount), (uint64_t)(pViewports)}; host_call(FN(commandBuffer, 115), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetScissor(VkCommandBuffer commandBuffer, uint32_t firstScissor, uint32_t scissorCount, const VkRect2D* pScissors) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstScissor), (uint64_t)(scissorCount), (uint64_t)(pScissors)}; host_call(FN(commandBuffer, 116), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetLineWidth(VkCommandBuffer commandBuffer, float lineWidth) { uint64_t a[16] = {real(commandBuffer), float_bits(lineWidth)}; host_call(FN(commandBuffer, 117), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthBias(VkCommandBuffer commandBuffer, float depthBiasConstantFactor, float depthBiasClamp, float depthBiasSlopeFactor) { uint64_t a[16] = {real(commandBuffer), float_bits(depthBiasConstantFactor), float_bits(depthBiasClamp), float_bits(depthBiasSlopeFactor)}; host_call(FN(commandBuffer, 118), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetBlendConstants(VkCommandBuffer commandBuffer, const float blendConstants[4]) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(blendConstants)}; host_call(FN(commandBuffer, 119), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthBounds(VkCommandBuffer commandBuffer, float minDepthBounds, float maxDepthBounds) { uint64_t a[16] = {real(commandBuffer), float_bits(minDepthBounds), float_bits(maxDepthBounds)}; host_call(FN(commandBuffer, 120), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetStencilCompareMask(VkCommandBuffer commandBuffer, VkStencilFaceFlags faceMask, uint32_t compareMask) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(faceMask), (uint64_t)(compareMask)}; host_call(FN(commandBuffer, 121), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetStencilWriteMask(VkCommandBuffer commandBuffer, VkStencilFaceFlags faceMask, uint32_t writeMask) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(faceMask), (uint64_t)(writeMask)}; host_call(FN(commandBuffer, 122), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetStencilReference(VkCommandBuffer commandBuffer, VkStencilFaceFlags faceMask, uint32_t reference) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(faceMask), (uint64_t)(reference)}; host_call(FN(commandBuffer, 123), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindIndexBuffer(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, VkIndexType indexType) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(indexType)}; host_call(FN(commandBuffer, 124), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindVertexBuffers(VkCommandBuffer commandBuffer, uint32_t firstBinding, uint32_t bindingCount, const VkBuffer* pBuffers, const VkDeviceSize* pOffsets) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstBinding), (uint64_t)(bindingCount), (uint64_t)(pBuffers), (uint64_t)(pOffsets)}; host_call(FN(commandBuffer, 125), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDraw(VkCommandBuffer commandBuffer, uint32_t vertexCount, uint32_t instanceCount, uint32_t firstVertex, uint32_t firstInstance) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(vertexCount), (uint64_t)(instanceCount), (uint64_t)(firstVertex), (uint64_t)(firstInstance)}; host_call(FN(commandBuffer, 126), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndexed(VkCommandBuffer commandBuffer, uint32_t indexCount, uint32_t instanceCount, uint32_t firstIndex, int32_t vertexOffset, uint32_t firstInstance) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(indexCount), (uint64_t)(instanceCount), (uint64_t)(firstIndex), (uint64_t)(vertexOffset), (uint64_t)(firstInstance)}; host_call(FN(commandBuffer, 127), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndirect(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, uint32_t drawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(drawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 128), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndexedIndirect(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, uint32_t drawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(drawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 129), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBlitImage(VkCommandBuffer commandBuffer, VkImage srcImage, VkImageLayout srcImageLayout, VkImage dstImage, VkImageLayout dstImageLayout, uint32_t regionCount, const VkImageBlit* pRegions, VkFilter filter) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(srcImage), (uint64_t)(srcImageLayout), (uint64_t)(dstImage), (uint64_t)(dstImageLayout), (uint64_t)(regionCount), (uint64_t)(pRegions), (uint64_t)(filter)}; host_call(FN(commandBuffer, 130), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdClearDepthStencilImage(VkCommandBuffer commandBuffer, VkImage image, VkImageLayout imageLayout, const VkClearDepthStencilValue* pDepthStencil, uint32_t rangeCount, const VkImageSubresourceRange* pRanges) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(image), (uint64_t)(imageLayout), (uint64_t)(pDepthStencil), (uint64_t)(rangeCount), (uint64_t)(pRanges)}; host_call(FN(commandBuffer, 131), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdClearAttachments(VkCommandBuffer commandBuffer, uint32_t attachmentCount, const VkClearAttachment* pAttachments, uint32_t rectCount, const VkClearRect* pRects) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(attachmentCount), (uint64_t)(pAttachments), (uint64_t)(rectCount), (uint64_t)(pRects)}; host_call(FN(commandBuffer, 132), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdResolveImage(VkCommandBuffer commandBuffer, VkImage srcImage, VkImageLayout srcImageLayout, VkImage dstImage, VkImageLayout dstImageLayout, uint32_t regionCount, const VkImageResolve* pRegions) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(srcImage), (uint64_t)(srcImageLayout), (uint64_t)(dstImage), (uint64_t)(dstImageLayout), (uint64_t)(regionCount), (uint64_t)(pRegions)}; host_call(FN(commandBuffer, 133), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginRenderPass(VkCommandBuffer commandBuffer, const VkRenderPassBeginInfo* pRenderPassBegin, VkSubpassContents contents) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pRenderPassBegin), (uint64_t)(contents)}; host_call(FN(commandBuffer, 134), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdNextSubpass(VkCommandBuffer commandBuffer, VkSubpassContents contents) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(contents)}; host_call(FN(commandBuffer, 135), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndRenderPass(VkCommandBuffer commandBuffer) { uint64_t a[16] = {real(commandBuffer)}; host_call(FN(commandBuffer, 136), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkEnumerateInstanceVersion(uint32_t* pApiVersion) { uint64_t a[16] = {(uint64_t)(pApiVersion)}; return (VkResult)host_call(global_fn(137), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBindBufferMemory2(VkDevice device, uint32_t bindInfoCount, const VkBindBufferMemoryInfo* pBindInfos) { uint64_t a[16] = {real(device), (uint64_t)(bindInfoCount), (uint64_t)(pBindInfos)}; return (VkResult)host_call(FN(device, 138), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBindImageMemory2(VkDevice device, uint32_t bindInfoCount, const VkBindImageMemoryInfo* pBindInfos) { uint64_t a[16] = {real(device), (uint64_t)(bindInfoCount), (uint64_t)(pBindInfos)}; return (VkResult)host_call(FN(device, 139), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceGroupPeerMemoryFeatures(VkDevice device, uint32_t heapIndex, uint32_t localDeviceIndex, uint32_t remoteDeviceIndex, VkPeerMemoryFeatureFlags* pPeerMemoryFeatures) { uint64_t a[16] = {real(device), (uint64_t)(heapIndex), (uint64_t)(localDeviceIndex), (uint64_t)(remoteDeviceIndex), (uint64_t)(pPeerMemoryFeatures)}; host_call(FN(device, 140), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDeviceMask(VkCommandBuffer commandBuffer, uint32_t deviceMask) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(deviceMask)}; host_call(FN(commandBuffer, 141), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetImageMemoryRequirements2(VkDevice device, const VkImageMemoryRequirementsInfo2* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 143), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetBufferMemoryRequirements2(VkDevice device, const VkBufferMemoryRequirementsInfo2* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 144), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetImageSparseMemoryRequirements2(VkDevice device, const VkImageSparseMemoryRequirementsInfo2* pInfo, uint32_t* pSparseMemoryRequirementCount, VkSparseImageMemoryRequirements2* pSparseMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pSparseMemoryRequirementCount), (uint64_t)(pSparseMemoryRequirements)}; host_call(FN(device, 145), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceFeatures2(VkPhysicalDevice physicalDevice, VkPhysicalDeviceFeatures2* pFeatures) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pFeatures)}; host_call(FN(physicalDevice, 146), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceProperties2(VkPhysicalDevice physicalDevice, VkPhysicalDeviceProperties2* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pProperties)}; host_call(FN(physicalDevice, 147), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceFormatProperties2(VkPhysicalDevice physicalDevice, VkFormat format, VkFormatProperties2* pFormatProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(format), (uint64_t)(pFormatProperties)}; host_call(FN(physicalDevice, 148), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceImageFormatProperties2(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceImageFormatInfo2* pImageFormatInfo, VkImageFormatProperties2* pImageFormatProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pImageFormatInfo), (uint64_t)(pImageFormatProperties)}; return (VkResult)host_call(FN(physicalDevice, 149), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceQueueFamilyProperties2(VkPhysicalDevice physicalDevice, uint32_t* pQueueFamilyPropertyCount, VkQueueFamilyProperties2* pQueueFamilyProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pQueueFamilyPropertyCount), (uint64_t)(pQueueFamilyProperties)}; host_call(FN(physicalDevice, 150), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceMemoryProperties2(VkPhysicalDevice physicalDevice, VkPhysicalDeviceMemoryProperties2* pMemoryProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pMemoryProperties)}; host_call(FN(physicalDevice, 151), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceSparseImageFormatProperties2(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceSparseImageFormatInfo2* pFormatInfo, uint32_t* pPropertyCount, VkSparseImageFormatProperties2* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pFormatInfo), (uint64_t)(pPropertyCount), (uint64_t)(pProperties)}; host_call(FN(physicalDevice, 152), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkTrimCommandPool(VkDevice device, VkCommandPool commandPool, VkCommandPoolTrimFlags flags) { uint64_t a[16] = {real(device), (uint64_t)(commandPool), (uint64_t)(flags)}; host_call(FN(device, 153), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceExternalBufferProperties(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceExternalBufferInfo* pExternalBufferInfo, VkExternalBufferProperties* pExternalBufferProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pExternalBufferInfo), (uint64_t)(pExternalBufferProperties)}; host_call(FN(physicalDevice, 155), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceExternalFenceProperties(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceExternalFenceInfo* pExternalFenceInfo, VkExternalFenceProperties* pExternalFenceProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pExternalFenceInfo), (uint64_t)(pExternalFenceProperties)}; host_call(FN(physicalDevice, 156), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceExternalSemaphoreProperties(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceExternalSemaphoreInfo* pExternalSemaphoreInfo, VkExternalSemaphoreProperties* pExternalSemaphoreProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pExternalSemaphoreInfo), (uint64_t)(pExternalSemaphoreProperties)}; host_call(FN(physicalDevice, 157), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDispatchBase(VkCommandBuffer commandBuffer, uint32_t baseGroupX, uint32_t baseGroupY, uint32_t baseGroupZ, uint32_t groupCountX, uint32_t groupCountY, uint32_t groupCountZ) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(baseGroupX), (uint64_t)(baseGroupY), (uint64_t)(baseGroupZ), (uint64_t)(groupCountX), (uint64_t)(groupCountY), (uint64_t)(groupCountZ)}; host_call(FN(commandBuffer, 158), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateDescriptorUpdateTemplate(VkDevice device, const VkDescriptorUpdateTemplateCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkDescriptorUpdateTemplate* pDescriptorUpdateTemplate) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pDescriptorUpdateTemplate)}; return (VkResult)host_call(FN(device, 159), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyDescriptorUpdateTemplate(VkDevice device, VkDescriptorUpdateTemplate descriptorUpdateTemplate, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(descriptorUpdateTemplate), 0}; host_call(FN(device, 160), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkUpdateDescriptorSetWithTemplate(VkDevice device, VkDescriptorSet descriptorSet, VkDescriptorUpdateTemplate descriptorUpdateTemplate, const void* pData) { uint64_t a[16] = {real(device), (uint64_t)(descriptorSet), (uint64_t)(descriptorUpdateTemplate), (uint64_t)(pData)}; host_call(FN(device, 161), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDescriptorSetLayoutSupport(VkDevice device, const VkDescriptorSetLayoutCreateInfo* pCreateInfo, VkDescriptorSetLayoutSupport* pSupport) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), (uint64_t)(pSupport)}; host_call(FN(device, 162), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateSamplerYcbcrConversion(VkDevice device, const VkSamplerYcbcrConversionCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkSamplerYcbcrConversion* pYcbcrConversion) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pYcbcrConversion)}; return (VkResult)host_call(FN(device, 163), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroySamplerYcbcrConversion(VkDevice device, VkSamplerYcbcrConversion ycbcrConversion, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(ycbcrConversion), 0}; host_call(FN(device, 164), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkResetQueryPool(VkDevice device, VkQueryPool queryPool, uint32_t firstQuery, uint32_t queryCount) { uint64_t a[16] = {real(device), (uint64_t)(queryPool), (uint64_t)(firstQuery), (uint64_t)(queryCount)}; host_call(FN(device, 165), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetSemaphoreCounterValue(VkDevice device, VkSemaphore semaphore, uint64_t* pValue) { uint64_t a[16] = {real(device), (uint64_t)(semaphore), (uint64_t)(pValue)}; return (VkResult)host_call(FN(device, 166), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkWaitSemaphores(VkDevice device, const VkSemaphoreWaitInfo* pWaitInfo, uint64_t timeout) { uint64_t a[16] = {real(device), (uint64_t)(pWaitInfo), (uint64_t)(timeout)}; return (VkResult)host_call(FN(device, 167), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkSignalSemaphore(VkDevice device, const VkSemaphoreSignalInfo* pSignalInfo) { uint64_t a[16] = {real(device), (uint64_t)(pSignalInfo)}; return (VkResult)host_call(FN(device, 168), a); }
static VKAPI_ATTR VkDeviceAddress VKAPI_CALL t_vkGetBufferDeviceAddress(VkDevice device, const VkBufferDeviceAddressInfo* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (VkDeviceAddress)host_call(FN(device, 169), a); }
static VKAPI_ATTR uint64_t VKAPI_CALL t_vkGetBufferOpaqueCaptureAddress(VkDevice device, const VkBufferDeviceAddressInfo* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (uint64_t)host_call(FN(device, 170), a); }
static VKAPI_ATTR uint64_t VKAPI_CALL t_vkGetDeviceMemoryOpaqueCaptureAddress(VkDevice device, const VkDeviceMemoryOpaqueCaptureAddressInfo* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (uint64_t)host_call(FN(device, 171), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndirectCount(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, VkBuffer countBuffer, VkDeviceSize countBufferOffset, uint32_t maxDrawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(countBuffer), (uint64_t)(countBufferOffset), (uint64_t)(maxDrawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 172), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndexedIndirectCount(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, VkBuffer countBuffer, VkDeviceSize countBufferOffset, uint32_t maxDrawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(countBuffer), (uint64_t)(countBufferOffset), (uint64_t)(maxDrawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 173), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateRenderPass2(VkDevice device, const VkRenderPassCreateInfo2* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkRenderPass* pRenderPass) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pRenderPass)}; return (VkResult)host_call(FN(device, 174), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginRenderPass2(VkCommandBuffer commandBuffer, const VkRenderPassBeginInfo* pRenderPassBegin, const VkSubpassBeginInfo* pSubpassBeginInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pRenderPassBegin), (uint64_t)(pSubpassBeginInfo)}; host_call(FN(commandBuffer, 175), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdNextSubpass2(VkCommandBuffer commandBuffer, const VkSubpassBeginInfo* pSubpassBeginInfo, const VkSubpassEndInfo* pSubpassEndInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pSubpassBeginInfo), (uint64_t)(pSubpassEndInfo)}; host_call(FN(commandBuffer, 176), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndRenderPass2(VkCommandBuffer commandBuffer, const VkSubpassEndInfo* pSubpassEndInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pSubpassEndInfo)}; host_call(FN(commandBuffer, 177), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceToolProperties(VkPhysicalDevice physicalDevice, uint32_t* pToolCount, VkPhysicalDeviceToolProperties* pToolProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pToolCount), (uint64_t)(pToolProperties)}; return (VkResult)host_call(FN(physicalDevice, 178), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreatePrivateDataSlot(VkDevice device, const VkPrivateDataSlotCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkPrivateDataSlot* pPrivateDataSlot) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pPrivateDataSlot)}; return (VkResult)host_call(FN(device, 179), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyPrivateDataSlot(VkDevice device, VkPrivateDataSlot privateDataSlot, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(privateDataSlot), 0}; host_call(FN(device, 180), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkSetPrivateData(VkDevice device, VkObjectType objectType, uint64_t objectHandle, VkPrivateDataSlot privateDataSlot, uint64_t data) { uint64_t a[16] = {real(device), (uint64_t)(objectType), (uint64_t)(objectHandle), (uint64_t)(privateDataSlot), (uint64_t)(data)}; return (VkResult)host_call(FN(device, 181), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPrivateData(VkDevice device, VkObjectType objectType, uint64_t objectHandle, VkPrivateDataSlot privateDataSlot, uint64_t* pData) { uint64_t a[16] = {real(device), (uint64_t)(objectType), (uint64_t)(objectHandle), (uint64_t)(privateDataSlot), (uint64_t)(pData)}; host_call(FN(device, 182), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPipelineBarrier2(VkCommandBuffer commandBuffer, const VkDependencyInfo* pDependencyInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pDependencyInfo)}; host_call(FN(commandBuffer, 183), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWriteTimestamp2(VkCommandBuffer commandBuffer, VkPipelineStageFlags2 stage, VkQueryPool queryPool, uint32_t query) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(stage), (uint64_t)(queryPool), (uint64_t)(query)}; host_call(FN(commandBuffer, 184), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyBuffer2(VkCommandBuffer commandBuffer, const VkCopyBufferInfo2* pCopyBufferInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyBufferInfo)}; host_call(FN(commandBuffer, 186), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyImage2(VkCommandBuffer commandBuffer, const VkCopyImageInfo2* pCopyImageInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyImageInfo)}; host_call(FN(commandBuffer, 187), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyBufferToImage2(VkCommandBuffer commandBuffer, const VkCopyBufferToImageInfo2* pCopyBufferToImageInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyBufferToImageInfo)}; host_call(FN(commandBuffer, 188), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyImageToBuffer2(VkCommandBuffer commandBuffer, const VkCopyImageToBufferInfo2* pCopyImageToBufferInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyImageToBufferInfo)}; host_call(FN(commandBuffer, 189), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceBufferMemoryRequirements(VkDevice device, const VkDeviceBufferMemoryRequirements* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 190), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceImageMemoryRequirements(VkDevice device, const VkDeviceImageMemoryRequirements* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 191), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceImageSparseMemoryRequirements(VkDevice device, const VkDeviceImageMemoryRequirements* pInfo, uint32_t* pSparseMemoryRequirementCount, VkSparseImageMemoryRequirements2* pSparseMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pSparseMemoryRequirementCount), (uint64_t)(pSparseMemoryRequirements)}; host_call(FN(device, 192), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetEvent2(VkCommandBuffer commandBuffer, VkEvent event, const VkDependencyInfo* pDependencyInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(event), (uint64_t)(pDependencyInfo)}; host_call(FN(commandBuffer, 193), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdResetEvent2(VkCommandBuffer commandBuffer, VkEvent event, VkPipelineStageFlags2 stageMask) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(event), (uint64_t)(stageMask)}; host_call(FN(commandBuffer, 194), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWaitEvents2(VkCommandBuffer commandBuffer, uint32_t eventCount, const VkEvent* pEvents, const VkDependencyInfo* pDependencyInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(eventCount), (uint64_t)(pEvents), (uint64_t)(pDependencyInfos)}; host_call(FN(commandBuffer, 195), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBlitImage2(VkCommandBuffer commandBuffer, const VkBlitImageInfo2* pBlitImageInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pBlitImageInfo)}; host_call(FN(commandBuffer, 196), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdResolveImage2(VkCommandBuffer commandBuffer, const VkResolveImageInfo2* pResolveImageInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pResolveImageInfo)}; host_call(FN(commandBuffer, 197), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginRendering(VkCommandBuffer commandBuffer, const VkRenderingInfo* pRenderingInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pRenderingInfo)}; host_call(FN(commandBuffer, 198), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndRendering(VkCommandBuffer commandBuffer) { uint64_t a[16] = {real(commandBuffer)}; host_call(FN(commandBuffer, 199), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetCullMode(VkCommandBuffer commandBuffer, VkCullModeFlags cullMode) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(cullMode)}; host_call(FN(commandBuffer, 200), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetFrontFace(VkCommandBuffer commandBuffer, VkFrontFace frontFace) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(frontFace)}; host_call(FN(commandBuffer, 201), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetPrimitiveTopology(VkCommandBuffer commandBuffer, VkPrimitiveTopology primitiveTopology) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(primitiveTopology)}; host_call(FN(commandBuffer, 202), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetViewportWithCount(VkCommandBuffer commandBuffer, uint32_t viewportCount, const VkViewport* pViewports) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(viewportCount), (uint64_t)(pViewports)}; host_call(FN(commandBuffer, 203), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetScissorWithCount(VkCommandBuffer commandBuffer, uint32_t scissorCount, const VkRect2D* pScissors) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(scissorCount), (uint64_t)(pScissors)}; host_call(FN(commandBuffer, 204), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindVertexBuffers2(VkCommandBuffer commandBuffer, uint32_t firstBinding, uint32_t bindingCount, const VkBuffer* pBuffers, const VkDeviceSize* pOffsets, const VkDeviceSize* pSizes, const VkDeviceSize* pStrides) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstBinding), (uint64_t)(bindingCount), (uint64_t)(pBuffers), (uint64_t)(pOffsets), (uint64_t)(pSizes), (uint64_t)(pStrides)}; host_call(FN(commandBuffer, 205), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthTestEnable(VkCommandBuffer commandBuffer, VkBool32 depthTestEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthTestEnable)}; host_call(FN(commandBuffer, 206), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthWriteEnable(VkCommandBuffer commandBuffer, VkBool32 depthWriteEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthWriteEnable)}; host_call(FN(commandBuffer, 207), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthCompareOp(VkCommandBuffer commandBuffer, VkCompareOp depthCompareOp) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthCompareOp)}; host_call(FN(commandBuffer, 208), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthBoundsTestEnable(VkCommandBuffer commandBuffer, VkBool32 depthBoundsTestEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthBoundsTestEnable)}; host_call(FN(commandBuffer, 209), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetStencilTestEnable(VkCommandBuffer commandBuffer, VkBool32 stencilTestEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(stencilTestEnable)}; host_call(FN(commandBuffer, 210), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetStencilOp(VkCommandBuffer commandBuffer, VkStencilFaceFlags faceMask, VkStencilOp failOp, VkStencilOp passOp, VkStencilOp depthFailOp, VkCompareOp compareOp) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(faceMask), (uint64_t)(failOp), (uint64_t)(passOp), (uint64_t)(depthFailOp), (uint64_t)(compareOp)}; host_call(FN(commandBuffer, 211), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetRasterizerDiscardEnable(VkCommandBuffer commandBuffer, VkBool32 rasterizerDiscardEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(rasterizerDiscardEnable)}; host_call(FN(commandBuffer, 212), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthBiasEnable(VkCommandBuffer commandBuffer, VkBool32 depthBiasEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthBiasEnable)}; host_call(FN(commandBuffer, 213), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetPrimitiveRestartEnable(VkCommandBuffer commandBuffer, VkBool32 primitiveRestartEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(primitiveRestartEnable)}; host_call(FN(commandBuffer, 214), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkMapMemory2(VkDevice device, const VkMemoryMapInfo* pMemoryMapInfo, void** ppData) { uint64_t a[16] = {real(device), (uint64_t)(pMemoryMapInfo), (uint64_t)(ppData)}; return (VkResult)host_call(FN(device, 215), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkUnmapMemory2(VkDevice device, const VkMemoryUnmapInfo* pMemoryUnmapInfo) { uint64_t a[16] = {real(device), (uint64_t)(pMemoryUnmapInfo)}; return (VkResult)host_call(FN(device, 216), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceImageSubresourceLayout(VkDevice device, const VkDeviceImageSubresourceInfo* pInfo, VkSubresourceLayout2* pLayout) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pLayout)}; host_call(FN(device, 217), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetImageSubresourceLayout2(VkDevice device, VkImage image, const VkImageSubresource2* pSubresource, VkSubresourceLayout2* pLayout) { uint64_t a[16] = {real(device), (uint64_t)(image), (uint64_t)(pSubresource), (uint64_t)(pLayout)}; host_call(FN(device, 218), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyMemoryToImage(VkDevice device, const VkCopyMemoryToImageInfo* pCopyMemoryToImageInfo) { uint64_t a[16] = {real(device), (uint64_t)(pCopyMemoryToImageInfo)}; return (VkResult)host_call(FN(device, 219), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyImageToMemory(VkDevice device, const VkCopyImageToMemoryInfo* pCopyImageToMemoryInfo) { uint64_t a[16] = {real(device), (uint64_t)(pCopyImageToMemoryInfo)}; return (VkResult)host_call(FN(device, 220), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyImageToImage(VkDevice device, const VkCopyImageToImageInfo* pCopyImageToImageInfo) { uint64_t a[16] = {real(device), (uint64_t)(pCopyImageToImageInfo)}; return (VkResult)host_call(FN(device, 221), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkTransitionImageLayout(VkDevice device, uint32_t transitionCount, const VkHostImageLayoutTransitionInfo* pTransitions) { uint64_t a[16] = {real(device), (uint64_t)(transitionCount), (uint64_t)(pTransitions)}; return (VkResult)host_call(FN(device, 222), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushDescriptorSet(VkCommandBuffer commandBuffer, VkPipelineBindPoint pipelineBindPoint, VkPipelineLayout layout, uint32_t set, uint32_t descriptorWriteCount, const VkWriteDescriptorSet* pDescriptorWrites) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pipelineBindPoint), (uint64_t)(layout), (uint64_t)(set), (uint64_t)(descriptorWriteCount), (uint64_t)(pDescriptorWrites)}; host_call(FN(commandBuffer, 223), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushDescriptorSetWithTemplate(VkCommandBuffer commandBuffer, VkDescriptorUpdateTemplate descriptorUpdateTemplate, VkPipelineLayout layout, uint32_t set, const void* pData) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(descriptorUpdateTemplate), (uint64_t)(layout), (uint64_t)(set), (uint64_t)(pData)}; host_call(FN(commandBuffer, 224), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindDescriptorSets2(VkCommandBuffer commandBuffer, const VkBindDescriptorSetsInfo* pBindDescriptorSetsInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pBindDescriptorSetsInfo)}; host_call(FN(commandBuffer, 225), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushConstants2(VkCommandBuffer commandBuffer, const VkPushConstantsInfo* pPushConstantsInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pPushConstantsInfo)}; host_call(FN(commandBuffer, 226), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushDescriptorSet2(VkCommandBuffer commandBuffer, const VkPushDescriptorSetInfo* pPushDescriptorSetInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pPushDescriptorSetInfo)}; host_call(FN(commandBuffer, 227), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushDescriptorSetWithTemplate2(VkCommandBuffer commandBuffer, const VkPushDescriptorSetWithTemplateInfo* pPushDescriptorSetWithTemplateInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pPushDescriptorSetWithTemplateInfo)}; host_call(FN(commandBuffer, 228), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetLineStipple(VkCommandBuffer commandBuffer, uint32_t lineStippleFactor, uint16_t lineStipplePattern) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(lineStippleFactor), (uint64_t)(lineStipplePattern)}; host_call(FN(commandBuffer, 229), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindIndexBuffer2(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, VkDeviceSize size, VkIndexType indexType) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(size), (uint64_t)(indexType)}; host_call(FN(commandBuffer, 230), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetRenderingAreaGranularity(VkDevice device, const VkRenderingAreaInfo* pRenderingAreaInfo, VkExtent2D* pGranularity) { uint64_t a[16] = {real(device), (uint64_t)(pRenderingAreaInfo), (uint64_t)(pGranularity)}; host_call(FN(device, 231), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetRenderingAttachmentLocations(VkCommandBuffer commandBuffer, const VkRenderingAttachmentLocationInfo* pLocationInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pLocationInfo)}; host_call(FN(commandBuffer, 232), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetRenderingInputAttachmentIndices(VkCommandBuffer commandBuffer, const VkRenderingInputAttachmentIndexInfo* pInputAttachmentIndexInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInputAttachmentIndexInfo)}; host_call(FN(commandBuffer, 233), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkDebugMarkerSetObjectTagEXT(VkDevice device, const VkDebugMarkerObjectTagInfoEXT* pTagInfo) { uint64_t a[16] = {real(device), (uint64_t)(pTagInfo)}; return (VkResult)host_call(FN(device, 234), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkDebugMarkerSetObjectNameEXT(VkDevice device, const VkDebugMarkerObjectNameInfoEXT* pNameInfo) { uint64_t a[16] = {real(device), (uint64_t)(pNameInfo)}; return (VkResult)host_call(FN(device, 235), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDebugMarkerBeginEXT(VkCommandBuffer commandBuffer, const VkDebugMarkerMarkerInfoEXT* pMarkerInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pMarkerInfo)}; host_call(FN(commandBuffer, 236), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDebugMarkerEndEXT(VkCommandBuffer commandBuffer) { uint64_t a[16] = {real(commandBuffer)}; host_call(FN(commandBuffer, 237), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDebugMarkerInsertEXT(VkCommandBuffer commandBuffer, const VkDebugMarkerMarkerInfoEXT* pMarkerInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pMarkerInfo)}; host_call(FN(commandBuffer, 238), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceVideoCapabilitiesKHR(VkPhysicalDevice physicalDevice, const VkVideoProfileInfoKHR* pVideoProfile, VkVideoCapabilitiesKHR* pCapabilities) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pVideoProfile), (uint64_t)(pCapabilities)}; return (VkResult)host_call(FN(physicalDevice, 239), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceVideoFormatPropertiesKHR(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceVideoFormatInfoKHR* pVideoFormatInfo, uint32_t* pVideoFormatPropertyCount, VkVideoFormatPropertiesKHR* pVideoFormatProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pVideoFormatInfo), (uint64_t)(pVideoFormatPropertyCount), (uint64_t)(pVideoFormatProperties)}; return (VkResult)host_call(FN(physicalDevice, 240), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateVideoSessionKHR(VkDevice device, const VkVideoSessionCreateInfoKHR* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkVideoSessionKHR* pVideoSession) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pVideoSession)}; return (VkResult)host_call(FN(device, 241), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyVideoSessionKHR(VkDevice device, VkVideoSessionKHR videoSession, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(videoSession), 0}; host_call(FN(device, 242), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetVideoSessionMemoryRequirementsKHR(VkDevice device, VkVideoSessionKHR videoSession, uint32_t* pMemoryRequirementsCount, VkVideoSessionMemoryRequirementsKHR* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(videoSession), (uint64_t)(pMemoryRequirementsCount), (uint64_t)(pMemoryRequirements)}; return (VkResult)host_call(FN(device, 243), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBindVideoSessionMemoryKHR(VkDevice device, VkVideoSessionKHR videoSession, uint32_t bindSessionMemoryInfoCount, const VkBindVideoSessionMemoryInfoKHR* pBindSessionMemoryInfos) { uint64_t a[16] = {real(device), (uint64_t)(videoSession), (uint64_t)(bindSessionMemoryInfoCount), (uint64_t)(pBindSessionMemoryInfos)}; return (VkResult)host_call(FN(device, 244), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateVideoSessionParametersKHR(VkDevice device, const VkVideoSessionParametersCreateInfoKHR* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkVideoSessionParametersKHR* pVideoSessionParameters) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pVideoSessionParameters)}; return (VkResult)host_call(FN(device, 245), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkUpdateVideoSessionParametersKHR(VkDevice device, VkVideoSessionParametersKHR videoSessionParameters, const VkVideoSessionParametersUpdateInfoKHR* pUpdateInfo) { uint64_t a[16] = {real(device), (uint64_t)(videoSessionParameters), (uint64_t)(pUpdateInfo)}; return (VkResult)host_call(FN(device, 246), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyVideoSessionParametersKHR(VkDevice device, VkVideoSessionParametersKHR videoSessionParameters, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(videoSessionParameters), 0}; host_call(FN(device, 247), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginVideoCodingKHR(VkCommandBuffer commandBuffer, const VkVideoBeginCodingInfoKHR* pBeginInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pBeginInfo)}; host_call(FN(commandBuffer, 248), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndVideoCodingKHR(VkCommandBuffer commandBuffer, const VkVideoEndCodingInfoKHR* pEndCodingInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pEndCodingInfo)}; host_call(FN(commandBuffer, 249), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdControlVideoCodingKHR(VkCommandBuffer commandBuffer, const VkVideoCodingControlInfoKHR* pCodingControlInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCodingControlInfo)}; host_call(FN(commandBuffer, 250), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDecodeVideoKHR(VkCommandBuffer commandBuffer, const VkVideoDecodeInfoKHR* pDecodeInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pDecodeInfo)}; host_call(FN(commandBuffer, 251), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindTransformFeedbackBuffersEXT(VkCommandBuffer commandBuffer, uint32_t firstBinding, uint32_t bindingCount, const VkBuffer* pBuffers, const VkDeviceSize* pOffsets, const VkDeviceSize* pSizes) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstBinding), (uint64_t)(bindingCount), (uint64_t)(pBuffers), (uint64_t)(pOffsets), (uint64_t)(pSizes)}; host_call(FN(commandBuffer, 252), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginTransformFeedbackEXT(VkCommandBuffer commandBuffer, uint32_t firstCounterBuffer, uint32_t counterBufferCount, const VkBuffer* pCounterBuffers, const VkDeviceSize* pCounterBufferOffsets) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstCounterBuffer), (uint64_t)(counterBufferCount), (uint64_t)(pCounterBuffers), (uint64_t)(pCounterBufferOffsets)}; host_call(FN(commandBuffer, 253), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndTransformFeedbackEXT(VkCommandBuffer commandBuffer, uint32_t firstCounterBuffer, uint32_t counterBufferCount, const VkBuffer* pCounterBuffers, const VkDeviceSize* pCounterBufferOffsets) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstCounterBuffer), (uint64_t)(counterBufferCount), (uint64_t)(pCounterBuffers), (uint64_t)(pCounterBufferOffsets)}; host_call(FN(commandBuffer, 254), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginQueryIndexedEXT(VkCommandBuffer commandBuffer, VkQueryPool queryPool, uint32_t query, VkQueryControlFlags flags, uint32_t index) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(queryPool), (uint64_t)(query), (uint64_t)(flags), (uint64_t)(index)}; host_call(FN(commandBuffer, 255), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndQueryIndexedEXT(VkCommandBuffer commandBuffer, VkQueryPool queryPool, uint32_t query, uint32_t index) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(queryPool), (uint64_t)(query), (uint64_t)(index)}; host_call(FN(commandBuffer, 256), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndirectByteCountEXT(VkCommandBuffer commandBuffer, uint32_t instanceCount, uint32_t firstInstance, VkBuffer counterBuffer, VkDeviceSize counterBufferOffset, uint32_t counterOffset, uint32_t vertexStride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(instanceCount), (uint64_t)(firstInstance), (uint64_t)(counterBuffer), (uint64_t)(counterBufferOffset), (uint64_t)(counterOffset), (uint64_t)(vertexStride)}; host_call(FN(commandBuffer, 257), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateCuModuleNVX(VkDevice device, const VkCuModuleCreateInfoNVX* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkCuModuleNVX* pModule) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pModule)}; return (VkResult)host_call(FN(device, 258), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateCuFunctionNVX(VkDevice device, const VkCuFunctionCreateInfoNVX* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkCuFunctionNVX* pFunction) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pFunction)}; return (VkResult)host_call(FN(device, 259), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyCuModuleNVX(VkDevice device, VkCuModuleNVX module, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(module), 0}; host_call(FN(device, 260), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyCuFunctionNVX(VkDevice device, VkCuFunctionNVX function, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(function), 0}; host_call(FN(device, 261), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCuLaunchKernelNVX(VkCommandBuffer commandBuffer, const VkCuLaunchInfoNVX* pLaunchInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pLaunchInfo)}; host_call(FN(commandBuffer, 262), a); }
static VKAPI_ATTR uint32_t VKAPI_CALL t_vkGetImageViewHandleNVX(VkDevice device, const VkImageViewHandleInfoNVX* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (uint32_t)host_call(FN(device, 263), a); }
static VKAPI_ATTR uint64_t VKAPI_CALL t_vkGetImageViewHandle64NVX(VkDevice device, const VkImageViewHandleInfoNVX* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (uint64_t)host_call(FN(device, 264), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetImageViewAddressNVX(VkDevice device, VkImageView imageView, VkImageViewAddressPropertiesNVX* pProperties) { uint64_t a[16] = {real(device), (uint64_t)(imageView), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(device, 265), a); }
static VKAPI_ATTR uint64_t VKAPI_CALL t_vkGetDeviceCombinedImageSamplerIndexNVX(VkDevice device, uint64_t imageViewIndex, uint64_t samplerIndex) { uint64_t a[16] = {real(device), (uint64_t)(imageViewIndex), (uint64_t)(samplerIndex)}; return (uint64_t)host_call(FN(device, 266), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndirectCountAMD(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, VkBuffer countBuffer, VkDeviceSize countBufferOffset, uint32_t maxDrawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(countBuffer), (uint64_t)(countBufferOffset), (uint64_t)(maxDrawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 267), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndexedIndirectCountAMD(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, VkBuffer countBuffer, VkDeviceSize countBufferOffset, uint32_t maxDrawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(countBuffer), (uint64_t)(countBufferOffset), (uint64_t)(maxDrawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 268), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetShaderInfoAMD(VkDevice device, VkPipeline pipeline, VkShaderStageFlagBits shaderStage, VkShaderInfoTypeAMD infoType, size_t* pInfoSize, void* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pipeline), (uint64_t)(shaderStage), (uint64_t)(infoType), (uint64_t)(pInfoSize), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 269), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginRenderingKHR(VkCommandBuffer commandBuffer, const VkRenderingInfo* pRenderingInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pRenderingInfo)}; host_call(FN(commandBuffer, 270), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndRenderingKHR(VkCommandBuffer commandBuffer) { uint64_t a[16] = {real(commandBuffer)}; host_call(FN(commandBuffer, 271), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceExternalImageFormatPropertiesNV(VkPhysicalDevice physicalDevice, VkFormat format, VkImageType type, VkImageTiling tiling, VkImageUsageFlags usage, VkImageCreateFlags flags, VkExternalMemoryHandleTypeFlagsNV externalHandleType, VkExternalImageFormatPropertiesNV* pExternalImageFormatProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(format), (uint64_t)(type), (uint64_t)(tiling), (uint64_t)(usage), (uint64_t)(flags), (uint64_t)(externalHandleType), (uint64_t)(pExternalImageFormatProperties)}; return (VkResult)host_call(FN(physicalDevice, 272), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceFeatures2KHR(VkPhysicalDevice physicalDevice, VkPhysicalDeviceFeatures2* pFeatures) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pFeatures)}; host_call(FN(physicalDevice, 273), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceProperties2KHR(VkPhysicalDevice physicalDevice, VkPhysicalDeviceProperties2* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pProperties)}; host_call(FN(physicalDevice, 274), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceFormatProperties2KHR(VkPhysicalDevice physicalDevice, VkFormat format, VkFormatProperties2* pFormatProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(format), (uint64_t)(pFormatProperties)}; host_call(FN(physicalDevice, 275), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceImageFormatProperties2KHR(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceImageFormatInfo2* pImageFormatInfo, VkImageFormatProperties2* pImageFormatProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pImageFormatInfo), (uint64_t)(pImageFormatProperties)}; return (VkResult)host_call(FN(physicalDevice, 276), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceQueueFamilyProperties2KHR(VkPhysicalDevice physicalDevice, uint32_t* pQueueFamilyPropertyCount, VkQueueFamilyProperties2* pQueueFamilyProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pQueueFamilyPropertyCount), (uint64_t)(pQueueFamilyProperties)}; host_call(FN(physicalDevice, 277), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceMemoryProperties2KHR(VkPhysicalDevice physicalDevice, VkPhysicalDeviceMemoryProperties2* pMemoryProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pMemoryProperties)}; host_call(FN(physicalDevice, 278), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceSparseImageFormatProperties2KHR(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceSparseImageFormatInfo2* pFormatInfo, uint32_t* pPropertyCount, VkSparseImageFormatProperties2* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pFormatInfo), (uint64_t)(pPropertyCount), (uint64_t)(pProperties)}; host_call(FN(physicalDevice, 279), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceGroupPeerMemoryFeaturesKHR(VkDevice device, uint32_t heapIndex, uint32_t localDeviceIndex, uint32_t remoteDeviceIndex, VkPeerMemoryFeatureFlags* pPeerMemoryFeatures) { uint64_t a[16] = {real(device), (uint64_t)(heapIndex), (uint64_t)(localDeviceIndex), (uint64_t)(remoteDeviceIndex), (uint64_t)(pPeerMemoryFeatures)}; host_call(FN(device, 280), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDeviceMaskKHR(VkCommandBuffer commandBuffer, uint32_t deviceMask) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(deviceMask)}; host_call(FN(commandBuffer, 281), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDispatchBaseKHR(VkCommandBuffer commandBuffer, uint32_t baseGroupX, uint32_t baseGroupY, uint32_t baseGroupZ, uint32_t groupCountX, uint32_t groupCountY, uint32_t groupCountZ) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(baseGroupX), (uint64_t)(baseGroupY), (uint64_t)(baseGroupZ), (uint64_t)(groupCountX), (uint64_t)(groupCountY), (uint64_t)(groupCountZ)}; host_call(FN(commandBuffer, 282), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetDeviceGroupPresentCapabilitiesKHR(VkDevice device, VkDeviceGroupPresentCapabilitiesKHR* pDeviceGroupPresentCapabilities) { uint64_t a[16] = {real(device), (uint64_t)(pDeviceGroupPresentCapabilities)}; return (VkResult)host_call(FN(device, 283), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetDeviceGroupSurfacePresentModesKHR(VkDevice device, VkSurfaceKHR surface, VkDeviceGroupPresentModeFlagsKHR* pModes) { uint64_t a[16] = {real(device), (uint64_t)(surface), (uint64_t)(pModes)}; return (VkResult)host_call(FN(device, 284), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDevicePresentRectanglesKHR(VkPhysicalDevice physicalDevice, VkSurfaceKHR surface, uint32_t* pRectCount, VkRect2D* pRects) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(surface), (uint64_t)(pRectCount), (uint64_t)(pRects)}; return (VkResult)host_call(FN(physicalDevice, 285), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkAcquireNextImage2KHR(VkDevice device, const VkAcquireNextImageInfoKHR* pAcquireInfo, uint32_t* pImageIndex) { uint64_t a[16] = {real(device), (uint64_t)(pAcquireInfo), (uint64_t)(pImageIndex)}; return (VkResult)host_call(FN(device, 286), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkTrimCommandPoolKHR(VkDevice device, VkCommandPool commandPool, VkCommandPoolTrimFlags flags) { uint64_t a[16] = {real(device), (uint64_t)(commandPool), (uint64_t)(flags)}; host_call(FN(device, 287), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceExternalBufferPropertiesKHR(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceExternalBufferInfo* pExternalBufferInfo, VkExternalBufferProperties* pExternalBufferProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pExternalBufferInfo), (uint64_t)(pExternalBufferProperties)}; host_call(FN(physicalDevice, 289), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetMemoryFdKHR(VkDevice device, const VkMemoryGetFdInfoKHR* pGetFdInfo, int* pFd) { uint64_t a[16] = {real(device), (uint64_t)(pGetFdInfo), (uint64_t)(pFd)}; return (VkResult)host_call(FN(device, 290), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetMemoryFdPropertiesKHR(VkDevice device, VkExternalMemoryHandleTypeFlagBits handleType, int fd, VkMemoryFdPropertiesKHR* pMemoryFdProperties) { uint64_t a[16] = {real(device), (uint64_t)(handleType), (uint64_t)(fd), (uint64_t)(pMemoryFdProperties)}; return (VkResult)host_call(FN(device, 291), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceExternalSemaphorePropertiesKHR(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceExternalSemaphoreInfo* pExternalSemaphoreInfo, VkExternalSemaphoreProperties* pExternalSemaphoreProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pExternalSemaphoreInfo), (uint64_t)(pExternalSemaphoreProperties)}; host_call(FN(physicalDevice, 292), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkImportSemaphoreFdKHR(VkDevice device, const VkImportSemaphoreFdInfoKHR* pImportSemaphoreFdInfo) { uint64_t a[16] = {real(device), (uint64_t)(pImportSemaphoreFdInfo)}; return (VkResult)host_call(FN(device, 293), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetSemaphoreFdKHR(VkDevice device, const VkSemaphoreGetFdInfoKHR* pGetFdInfo, int* pFd) { uint64_t a[16] = {real(device), (uint64_t)(pGetFdInfo), (uint64_t)(pFd)}; return (VkResult)host_call(FN(device, 294), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushDescriptorSetKHR(VkCommandBuffer commandBuffer, VkPipelineBindPoint pipelineBindPoint, VkPipelineLayout layout, uint32_t set, uint32_t descriptorWriteCount, const VkWriteDescriptorSet* pDescriptorWrites) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pipelineBindPoint), (uint64_t)(layout), (uint64_t)(set), (uint64_t)(descriptorWriteCount), (uint64_t)(pDescriptorWrites)}; host_call(FN(commandBuffer, 295), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushDescriptorSetWithTemplateKHR(VkCommandBuffer commandBuffer, VkDescriptorUpdateTemplate descriptorUpdateTemplate, VkPipelineLayout layout, uint32_t set, const void* pData) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(descriptorUpdateTemplate), (uint64_t)(layout), (uint64_t)(set), (uint64_t)(pData)}; host_call(FN(commandBuffer, 296), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginConditionalRenderingEXT(VkCommandBuffer commandBuffer, const VkConditionalRenderingBeginInfoEXT* pConditionalRenderingBegin) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pConditionalRenderingBegin)}; host_call(FN(commandBuffer, 297), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndConditionalRenderingEXT(VkCommandBuffer commandBuffer) { uint64_t a[16] = {real(commandBuffer)}; host_call(FN(commandBuffer, 298), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateDescriptorUpdateTemplateKHR(VkDevice device, const VkDescriptorUpdateTemplateCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkDescriptorUpdateTemplate* pDescriptorUpdateTemplate) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pDescriptorUpdateTemplate)}; return (VkResult)host_call(FN(device, 299), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyDescriptorUpdateTemplateKHR(VkDevice device, VkDescriptorUpdateTemplate descriptorUpdateTemplate, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(descriptorUpdateTemplate), 0}; host_call(FN(device, 300), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkUpdateDescriptorSetWithTemplateKHR(VkDevice device, VkDescriptorSet descriptorSet, VkDescriptorUpdateTemplate descriptorUpdateTemplate, const void* pData) { uint64_t a[16] = {real(device), (uint64_t)(descriptorSet), (uint64_t)(descriptorUpdateTemplate), (uint64_t)(pData)}; host_call(FN(device, 301), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetViewportWScalingNV(VkCommandBuffer commandBuffer, uint32_t firstViewport, uint32_t viewportCount, const VkViewportWScalingNV* pViewportWScalings) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstViewport), (uint64_t)(viewportCount), (uint64_t)(pViewportWScalings)}; host_call(FN(commandBuffer, 302), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDiscardRectangleEXT(VkCommandBuffer commandBuffer, uint32_t firstDiscardRectangle, uint32_t discardRectangleCount, const VkRect2D* pDiscardRectangles) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstDiscardRectangle), (uint64_t)(discardRectangleCount), (uint64_t)(pDiscardRectangles)}; host_call(FN(commandBuffer, 303), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDiscardRectangleEnableEXT(VkCommandBuffer commandBuffer, VkBool32 discardRectangleEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(discardRectangleEnable)}; host_call(FN(commandBuffer, 304), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDiscardRectangleModeEXT(VkCommandBuffer commandBuffer, VkDiscardRectangleModeEXT discardRectangleMode) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(discardRectangleMode)}; host_call(FN(commandBuffer, 305), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateRenderPass2KHR(VkDevice device, const VkRenderPassCreateInfo2* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkRenderPass* pRenderPass) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pRenderPass)}; return (VkResult)host_call(FN(device, 306), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginRenderPass2KHR(VkCommandBuffer commandBuffer, const VkRenderPassBeginInfo* pRenderPassBegin, const VkSubpassBeginInfo* pSubpassBeginInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pRenderPassBegin), (uint64_t)(pSubpassBeginInfo)}; host_call(FN(commandBuffer, 307), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdNextSubpass2KHR(VkCommandBuffer commandBuffer, const VkSubpassBeginInfo* pSubpassBeginInfo, const VkSubpassEndInfo* pSubpassEndInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pSubpassBeginInfo), (uint64_t)(pSubpassEndInfo)}; host_call(FN(commandBuffer, 308), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndRenderPass2KHR(VkCommandBuffer commandBuffer, const VkSubpassEndInfo* pSubpassEndInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pSubpassEndInfo)}; host_call(FN(commandBuffer, 309), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceExternalFencePropertiesKHR(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceExternalFenceInfo* pExternalFenceInfo, VkExternalFenceProperties* pExternalFenceProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pExternalFenceInfo), (uint64_t)(pExternalFenceProperties)}; host_call(FN(physicalDevice, 310), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkImportFenceFdKHR(VkDevice device, const VkImportFenceFdInfoKHR* pImportFenceFdInfo) { uint64_t a[16] = {real(device), (uint64_t)(pImportFenceFdInfo)}; return (VkResult)host_call(FN(device, 311), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetFenceFdKHR(VkDevice device, const VkFenceGetFdInfoKHR* pGetFdInfo, int* pFd) { uint64_t a[16] = {real(device), (uint64_t)(pGetFdInfo), (uint64_t)(pFd)}; return (VkResult)host_call(FN(device, 312), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkEnumeratePhysicalDeviceQueueFamilyPerformanceQueryCountersKHR(VkPhysicalDevice physicalDevice, uint32_t queueFamilyIndex, uint32_t* pCounterCount, VkPerformanceCounterKHR* pCounters, VkPerformanceCounterDescriptionKHR* pCounterDescriptions) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(queueFamilyIndex), (uint64_t)(pCounterCount), (uint64_t)(pCounters), (uint64_t)(pCounterDescriptions)}; return (VkResult)host_call(FN(physicalDevice, 313), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceQueueFamilyPerformanceQueryPassesKHR(VkPhysicalDevice physicalDevice, const VkQueryPoolPerformanceCreateInfoKHR* pPerformanceQueryCreateInfo, uint32_t* pNumPasses) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pPerformanceQueryCreateInfo), (uint64_t)(pNumPasses)}; host_call(FN(physicalDevice, 314), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkAcquireProfilingLockKHR(VkDevice device, const VkAcquireProfilingLockInfoKHR* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 315), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkReleaseProfilingLockKHR(VkDevice device) { uint64_t a[16] = {real(device)}; host_call(FN(device, 316), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateGpaSessionAMD(VkDevice device, const VkGpaSessionCreateInfoAMD* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkGpaSessionAMD* pGpaSession) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pGpaSession)}; return (VkResult)host_call(FN(device, 317), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyGpaSessionAMD(VkDevice device, VkGpaSessionAMD gpaSession, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(gpaSession), 0}; host_call(FN(device, 318), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkSetGpaDeviceClockModeAMD(VkDevice device, VkGpaDeviceClockModeInfoAMD* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 319), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetGpaDeviceClockInfoAMD(VkDevice device, VkGpaDeviceGetClockInfoAMD* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 320), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCmdBeginGpaSessionAMD(VkCommandBuffer commandBuffer, VkGpaSessionAMD gpaSession) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(gpaSession)}; return (VkResult)host_call(FN(commandBuffer, 321), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCmdEndGpaSessionAMD(VkCommandBuffer commandBuffer, VkGpaSessionAMD gpaSession) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(gpaSession)}; return (VkResult)host_call(FN(commandBuffer, 322), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCmdBeginGpaSampleAMD(VkCommandBuffer commandBuffer, VkGpaSessionAMD gpaSession, const VkGpaSampleBeginInfoAMD* pGpaSampleBeginInfo, uint32_t* pSampleID) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(gpaSession), (uint64_t)(pGpaSampleBeginInfo), (uint64_t)(pSampleID)}; return (VkResult)host_call(FN(commandBuffer, 323), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndGpaSampleAMD(VkCommandBuffer commandBuffer, VkGpaSessionAMD gpaSession, uint32_t sampleID) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(gpaSession), (uint64_t)(sampleID)}; host_call(FN(commandBuffer, 324), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetGpaSessionStatusAMD(VkDevice device, VkGpaSessionAMD gpaSession) { uint64_t a[16] = {real(device), (uint64_t)(gpaSession)}; return (VkResult)host_call(FN(device, 325), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetGpaSessionResultsAMD(VkDevice device, VkGpaSessionAMD gpaSession, uint32_t sampleID, size_t* pSizeInBytes, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(gpaSession), (uint64_t)(sampleID), (uint64_t)(pSizeInBytes), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 326), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkResetGpaSessionAMD(VkDevice device, VkGpaSessionAMD gpaSession) { uint64_t a[16] = {real(device), (uint64_t)(gpaSession)}; return (VkResult)host_call(FN(device, 327), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyGpaSessionResultsAMD(VkCommandBuffer commandBuffer, VkGpaSessionAMD gpaSession) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(gpaSession)}; host_call(FN(commandBuffer, 328), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkWriteSamplerDescriptorsEXT(VkDevice device, uint32_t samplerCount, const VkSamplerCreateInfo* pSamplers, const VkHostAddressRangeEXT* pDescriptors) { uint64_t a[16] = {real(device), (uint64_t)(samplerCount), (uint64_t)(pSamplers), (uint64_t)(pDescriptors)}; return (VkResult)host_call(FN(device, 329), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkWriteResourceDescriptorsEXT(VkDevice device, uint32_t resourceCount, const VkResourceDescriptorInfoEXT* pResources, const VkHostAddressRangeEXT* pDescriptors) { uint64_t a[16] = {real(device), (uint64_t)(resourceCount), (uint64_t)(pResources), (uint64_t)(pDescriptors)}; return (VkResult)host_call(FN(device, 330), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindSamplerHeapEXT(VkCommandBuffer commandBuffer, const VkBindHeapInfoEXT* pBindInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pBindInfo)}; host_call(FN(commandBuffer, 331), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindResourceHeapEXT(VkCommandBuffer commandBuffer, const VkBindHeapInfoEXT* pBindInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pBindInfo)}; host_call(FN(commandBuffer, 332), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushDataEXT(VkCommandBuffer commandBuffer, const VkPushDataInfoEXT* pPushDataInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pPushDataInfo)}; host_call(FN(commandBuffer, 333), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetImageOpaqueCaptureDataEXT(VkDevice device, uint32_t imageCount, const VkImage* pImages, VkHostAddressRangeEXT* pDatas) { uint64_t a[16] = {real(device), (uint64_t)(imageCount), (uint64_t)(pImages), (uint64_t)(pDatas)}; return (VkResult)host_call(FN(device, 334), a); }
static VKAPI_ATTR VkDeviceSize VKAPI_CALL t_vkGetPhysicalDeviceDescriptorSizeEXT(VkPhysicalDevice physicalDevice, VkDescriptorType descriptorType) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(descriptorType)}; return (VkDeviceSize)host_call(FN(physicalDevice, 335), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkRegisterCustomBorderColorEXT(VkDevice device, const VkSamplerCustomBorderColorCreateInfoEXT* pBorderColor, VkBool32 requestIndex, uint32_t* pIndex) { uint64_t a[16] = {real(device), (uint64_t)(pBorderColor), (uint64_t)(requestIndex), (uint64_t)(pIndex)}; return (VkResult)host_call(FN(device, 336), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkUnregisterCustomBorderColorEXT(VkDevice device, uint32_t index) { uint64_t a[16] = {real(device), (uint64_t)(index)}; host_call(FN(device, 337), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetTensorOpaqueCaptureDataARM(VkDevice device, uint32_t tensorCount, const VkTensorARM* pTensors, VkHostAddressRangeEXT* pDatas) { uint64_t a[16] = {real(device), (uint64_t)(tensorCount), (uint64_t)(pTensors), (uint64_t)(pDatas)}; return (VkResult)host_call(FN(device, 338), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetSampleLocationsEXT(VkCommandBuffer commandBuffer, const VkSampleLocationsInfoEXT* pSampleLocationsInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pSampleLocationsInfo)}; host_call(FN(commandBuffer, 339), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceMultisamplePropertiesEXT(VkPhysicalDevice physicalDevice, VkSampleCountFlagBits samples, VkMultisamplePropertiesEXT* pMultisampleProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(samples), (uint64_t)(pMultisampleProperties)}; host_call(FN(physicalDevice, 340), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetImageMemoryRequirements2KHR(VkDevice device, const VkImageMemoryRequirementsInfo2* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 341), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetBufferMemoryRequirements2KHR(VkDevice device, const VkBufferMemoryRequirementsInfo2* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 342), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetImageSparseMemoryRequirements2KHR(VkDevice device, const VkImageSparseMemoryRequirementsInfo2* pInfo, uint32_t* pSparseMemoryRequirementCount, VkSparseImageMemoryRequirements2* pSparseMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pSparseMemoryRequirementCount), (uint64_t)(pSparseMemoryRequirements)}; host_call(FN(device, 343), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateAccelerationStructureKHR(VkDevice device, const VkAccelerationStructureCreateInfoKHR* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkAccelerationStructureKHR* pAccelerationStructure) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pAccelerationStructure)}; return (VkResult)host_call(FN(device, 344), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyAccelerationStructureKHR(VkDevice device, VkAccelerationStructureKHR accelerationStructure, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(accelerationStructure), 0}; host_call(FN(device, 345), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBuildAccelerationStructuresKHR(VkCommandBuffer commandBuffer, uint32_t infoCount, const VkAccelerationStructureBuildGeometryInfoKHR* pInfos, const VkAccelerationStructureBuildRangeInfoKHR* const* ppBuildRangeInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(infoCount), (uint64_t)(pInfos), (uint64_t)(ppBuildRangeInfos)}; host_call(FN(commandBuffer, 346), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBuildAccelerationStructuresIndirectKHR(VkCommandBuffer commandBuffer, uint32_t infoCount, const VkAccelerationStructureBuildGeometryInfoKHR* pInfos, const VkDeviceAddress* pIndirectDeviceAddresses, const uint32_t* pIndirectStrides, const uint32_t* const* ppMaxPrimitiveCounts) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(infoCount), (uint64_t)(pInfos), (uint64_t)(pIndirectDeviceAddresses), (uint64_t)(pIndirectStrides), (uint64_t)(ppMaxPrimitiveCounts)}; host_call(FN(commandBuffer, 347), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBuildAccelerationStructuresKHR(VkDevice device, VkDeferredOperationKHR deferredOperation, uint32_t infoCount, const VkAccelerationStructureBuildGeometryInfoKHR* pInfos, const VkAccelerationStructureBuildRangeInfoKHR* const* ppBuildRangeInfos) { uint64_t a[16] = {real(device), (uint64_t)(deferredOperation), (uint64_t)(infoCount), (uint64_t)(pInfos), (uint64_t)(ppBuildRangeInfos)}; return (VkResult)host_call(FN(device, 348), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyAccelerationStructureKHR(VkDevice device, VkDeferredOperationKHR deferredOperation, const VkCopyAccelerationStructureInfoKHR* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(deferredOperation), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 349), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyAccelerationStructureToMemoryKHR(VkDevice device, VkDeferredOperationKHR deferredOperation, const VkCopyAccelerationStructureToMemoryInfoKHR* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(deferredOperation), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 350), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyMemoryToAccelerationStructureKHR(VkDevice device, VkDeferredOperationKHR deferredOperation, const VkCopyMemoryToAccelerationStructureInfoKHR* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(deferredOperation), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 351), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkWriteAccelerationStructuresPropertiesKHR(VkDevice device, uint32_t accelerationStructureCount, const VkAccelerationStructureKHR* pAccelerationStructures, VkQueryType queryType, size_t dataSize, void* pData, size_t stride) { uint64_t a[16] = {real(device), (uint64_t)(accelerationStructureCount), (uint64_t)(pAccelerationStructures), (uint64_t)(queryType), (uint64_t)(dataSize), (uint64_t)(pData), (uint64_t)(stride)}; return (VkResult)host_call(FN(device, 352), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyAccelerationStructureKHR(VkCommandBuffer commandBuffer, const VkCopyAccelerationStructureInfoKHR* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 353), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyAccelerationStructureToMemoryKHR(VkCommandBuffer commandBuffer, const VkCopyAccelerationStructureToMemoryInfoKHR* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 354), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyMemoryToAccelerationStructureKHR(VkCommandBuffer commandBuffer, const VkCopyMemoryToAccelerationStructureInfoKHR* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 355), a); }
static VKAPI_ATTR VkDeviceAddress VKAPI_CALL t_vkGetAccelerationStructureDeviceAddressKHR(VkDevice device, const VkAccelerationStructureDeviceAddressInfoKHR* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (VkDeviceAddress)host_call(FN(device, 356), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWriteAccelerationStructuresPropertiesKHR(VkCommandBuffer commandBuffer, uint32_t accelerationStructureCount, const VkAccelerationStructureKHR* pAccelerationStructures, VkQueryType queryType, VkQueryPool queryPool, uint32_t firstQuery) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(accelerationStructureCount), (uint64_t)(pAccelerationStructures), (uint64_t)(queryType), (uint64_t)(queryPool), (uint64_t)(firstQuery)}; host_call(FN(commandBuffer, 357), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceAccelerationStructureCompatibilityKHR(VkDevice device, const VkAccelerationStructureVersionInfoKHR* pVersionInfo, VkAccelerationStructureCompatibilityKHR* pCompatibility) { uint64_t a[16] = {real(device), (uint64_t)(pVersionInfo), (uint64_t)(pCompatibility)}; host_call(FN(device, 358), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetAccelerationStructureBuildSizesKHR(VkDevice device, VkAccelerationStructureBuildTypeKHR buildType, const VkAccelerationStructureBuildGeometryInfoKHR* pBuildInfo, const uint32_t* pMaxPrimitiveCounts, VkAccelerationStructureBuildSizesInfoKHR* pSizeInfo) { uint64_t a[16] = {real(device), (uint64_t)(buildType), (uint64_t)(pBuildInfo), (uint64_t)(pMaxPrimitiveCounts), (uint64_t)(pSizeInfo)}; host_call(FN(device, 359), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdTraceRaysKHR(VkCommandBuffer commandBuffer, const VkStridedDeviceAddressRegionKHR* pRaygenShaderBindingTable, const VkStridedDeviceAddressRegionKHR* pMissShaderBindingTable, const VkStridedDeviceAddressRegionKHR* pHitShaderBindingTable, const VkStridedDeviceAddressRegionKHR* pCallableShaderBindingTable, uint32_t width, uint32_t height, uint32_t depth) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pRaygenShaderBindingTable), (uint64_t)(pMissShaderBindingTable), (uint64_t)(pHitShaderBindingTable), (uint64_t)(pCallableShaderBindingTable), (uint64_t)(width), (uint64_t)(height), (uint64_t)(depth)}; host_call(FN(commandBuffer, 360), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateRayTracingPipelinesKHR(VkDevice device, VkDeferredOperationKHR deferredOperation, VkPipelineCache pipelineCache, uint32_t createInfoCount, const VkRayTracingPipelineCreateInfoKHR* pCreateInfos, const VkAllocationCallbacks* pAllocator, VkPipeline* pPipelines) { uint64_t a[16] = {real(device), (uint64_t)(deferredOperation), (uint64_t)(pipelineCache), (uint64_t)(createInfoCount), (uint64_t)(pCreateInfos), 0, (uint64_t)(pPipelines)}; return (VkResult)host_call(FN(device, 361), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetRayTracingShaderGroupHandlesKHR(VkDevice device, VkPipeline pipeline, uint32_t firstGroup, uint32_t groupCount, size_t dataSize, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pipeline), (uint64_t)(firstGroup), (uint64_t)(groupCount), (uint64_t)(dataSize), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 362), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetRayTracingCaptureReplayShaderGroupHandlesKHR(VkDevice device, VkPipeline pipeline, uint32_t firstGroup, uint32_t groupCount, size_t dataSize, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pipeline), (uint64_t)(firstGroup), (uint64_t)(groupCount), (uint64_t)(dataSize), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 363), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdTraceRaysIndirectKHR(VkCommandBuffer commandBuffer, const VkStridedDeviceAddressRegionKHR* pRaygenShaderBindingTable, const VkStridedDeviceAddressRegionKHR* pMissShaderBindingTable, const VkStridedDeviceAddressRegionKHR* pHitShaderBindingTable, const VkStridedDeviceAddressRegionKHR* pCallableShaderBindingTable, VkDeviceAddress indirectDeviceAddress) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pRaygenShaderBindingTable), (uint64_t)(pMissShaderBindingTable), (uint64_t)(pHitShaderBindingTable), (uint64_t)(pCallableShaderBindingTable), (uint64_t)(indirectDeviceAddress)}; host_call(FN(commandBuffer, 364), a); }
static VKAPI_ATTR VkDeviceSize VKAPI_CALL t_vkGetRayTracingShaderGroupStackSizeKHR(VkDevice device, VkPipeline pipeline, uint32_t group, VkShaderGroupShaderKHR groupShader) { uint64_t a[16] = {real(device), (uint64_t)(pipeline), (uint64_t)(group), (uint64_t)(groupShader)}; return (VkDeviceSize)host_call(FN(device, 365), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetRayTracingPipelineStackSizeKHR(VkCommandBuffer commandBuffer, uint32_t pipelineStackSize) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pipelineStackSize)}; host_call(FN(commandBuffer, 366), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateSamplerYcbcrConversionKHR(VkDevice device, const VkSamplerYcbcrConversionCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkSamplerYcbcrConversion* pYcbcrConversion) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pYcbcrConversion)}; return (VkResult)host_call(FN(device, 367), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroySamplerYcbcrConversionKHR(VkDevice device, VkSamplerYcbcrConversion ycbcrConversion, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(ycbcrConversion), 0}; host_call(FN(device, 368), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBindBufferMemory2KHR(VkDevice device, uint32_t bindInfoCount, const VkBindBufferMemoryInfo* pBindInfos) { uint64_t a[16] = {real(device), (uint64_t)(bindInfoCount), (uint64_t)(pBindInfos)}; return (VkResult)host_call(FN(device, 369), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBindImageMemory2KHR(VkDevice device, uint32_t bindInfoCount, const VkBindImageMemoryInfo* pBindInfos) { uint64_t a[16] = {real(device), (uint64_t)(bindInfoCount), (uint64_t)(pBindInfos)}; return (VkResult)host_call(FN(device, 370), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetImageDrmFormatModifierPropertiesEXT(VkDevice device, VkImage image, VkImageDrmFormatModifierPropertiesEXT* pProperties) { uint64_t a[16] = {real(device), (uint64_t)(image), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(device, 371), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateValidationCacheEXT(VkDevice device, const VkValidationCacheCreateInfoEXT* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkValidationCacheEXT* pValidationCache) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pValidationCache)}; return (VkResult)host_call(FN(device, 372), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyValidationCacheEXT(VkDevice device, VkValidationCacheEXT validationCache, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(validationCache), 0}; host_call(FN(device, 373), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkMergeValidationCachesEXT(VkDevice device, VkValidationCacheEXT dstCache, uint32_t srcCacheCount, const VkValidationCacheEXT* pSrcCaches) { uint64_t a[16] = {real(device), (uint64_t)(dstCache), (uint64_t)(srcCacheCount), (uint64_t)(pSrcCaches)}; return (VkResult)host_call(FN(device, 374), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetValidationCacheDataEXT(VkDevice device, VkValidationCacheEXT validationCache, size_t* pDataSize, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(validationCache), (uint64_t)(pDataSize), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 375), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindShadingRateImageNV(VkCommandBuffer commandBuffer, VkImageView imageView, VkImageLayout imageLayout) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(imageView), (uint64_t)(imageLayout)}; host_call(FN(commandBuffer, 376), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetViewportShadingRatePaletteNV(VkCommandBuffer commandBuffer, uint32_t firstViewport, uint32_t viewportCount, const VkShadingRatePaletteNV* pShadingRatePalettes) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstViewport), (uint64_t)(viewportCount), (uint64_t)(pShadingRatePalettes)}; host_call(FN(commandBuffer, 377), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetCoarseSampleOrderNV(VkCommandBuffer commandBuffer, VkCoarseSampleOrderTypeNV sampleOrderType, uint32_t customSampleOrderCount, const VkCoarseSampleOrderCustomNV* pCustomSampleOrders) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(sampleOrderType), (uint64_t)(customSampleOrderCount), (uint64_t)(pCustomSampleOrders)}; host_call(FN(commandBuffer, 378), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateAccelerationStructureNV(VkDevice device, const VkAccelerationStructureCreateInfoNV* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkAccelerationStructureNV* pAccelerationStructure) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pAccelerationStructure)}; return (VkResult)host_call(FN(device, 379), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyAccelerationStructureNV(VkDevice device, VkAccelerationStructureNV accelerationStructure, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(accelerationStructure), 0}; host_call(FN(device, 380), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetAccelerationStructureMemoryRequirementsNV(VkDevice device, const VkAccelerationStructureMemoryRequirementsInfoNV* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 381), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBindAccelerationStructureMemoryNV(VkDevice device, uint32_t bindInfoCount, const VkBindAccelerationStructureMemoryInfoNV* pBindInfos) { uint64_t a[16] = {real(device), (uint64_t)(bindInfoCount), (uint64_t)(pBindInfos)}; return (VkResult)host_call(FN(device, 382), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBuildAccelerationStructureNV(VkCommandBuffer commandBuffer, const VkAccelerationStructureInfoNV* pInfo, VkBuffer instanceData, VkDeviceSize instanceOffset, VkBool32 update, VkAccelerationStructureNV dst, VkAccelerationStructureNV src, VkBuffer scratch, VkDeviceSize scratchOffset) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo), (uint64_t)(instanceData), (uint64_t)(instanceOffset), (uint64_t)(update), (uint64_t)(dst), (uint64_t)(src), (uint64_t)(scratch), (uint64_t)(scratchOffset)}; host_call(FN(commandBuffer, 383), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyAccelerationStructureNV(VkCommandBuffer commandBuffer, VkAccelerationStructureNV dst, VkAccelerationStructureNV src, VkCopyAccelerationStructureModeKHR mode) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(dst), (uint64_t)(src), (uint64_t)(mode)}; host_call(FN(commandBuffer, 384), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdTraceRaysNV(VkCommandBuffer commandBuffer, VkBuffer raygenShaderBindingTableBuffer, VkDeviceSize raygenShaderBindingOffset, VkBuffer missShaderBindingTableBuffer, VkDeviceSize missShaderBindingOffset, VkDeviceSize missShaderBindingStride, VkBuffer hitShaderBindingTableBuffer, VkDeviceSize hitShaderBindingOffset, VkDeviceSize hitShaderBindingStride, VkBuffer callableShaderBindingTableBuffer, VkDeviceSize callableShaderBindingOffset, VkDeviceSize callableShaderBindingStride, uint32_t width, uint32_t height, uint32_t depth) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(raygenShaderBindingTableBuffer), (uint64_t)(raygenShaderBindingOffset), (uint64_t)(missShaderBindingTableBuffer), (uint64_t)(missShaderBindingOffset), (uint64_t)(missShaderBindingStride), (uint64_t)(hitShaderBindingTableBuffer), (uint64_t)(hitShaderBindingOffset), (uint64_t)(hitShaderBindingStride), (uint64_t)(callableShaderBindingTableBuffer), (uint64_t)(callableShaderBindingOffset), (uint64_t)(callableShaderBindingStride), (uint64_t)(width), (uint64_t)(height), (uint64_t)(depth)}; host_call(FN(commandBuffer, 385), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateRayTracingPipelinesNV(VkDevice device, VkPipelineCache pipelineCache, uint32_t createInfoCount, const VkRayTracingPipelineCreateInfoNV* pCreateInfos, const VkAllocationCallbacks* pAllocator, VkPipeline* pPipelines) { uint64_t a[16] = {real(device), (uint64_t)(pipelineCache), (uint64_t)(createInfoCount), (uint64_t)(pCreateInfos), 0, (uint64_t)(pPipelines)}; return (VkResult)host_call(FN(device, 386), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetRayTracingShaderGroupHandlesNV(VkDevice device, VkPipeline pipeline, uint32_t firstGroup, uint32_t groupCount, size_t dataSize, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pipeline), (uint64_t)(firstGroup), (uint64_t)(groupCount), (uint64_t)(dataSize), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 387), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetAccelerationStructureHandleNV(VkDevice device, VkAccelerationStructureNV accelerationStructure, size_t dataSize, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(accelerationStructure), (uint64_t)(dataSize), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 388), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWriteAccelerationStructuresPropertiesNV(VkCommandBuffer commandBuffer, uint32_t accelerationStructureCount, const VkAccelerationStructureNV* pAccelerationStructures, VkQueryType queryType, VkQueryPool queryPool, uint32_t firstQuery) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(accelerationStructureCount), (uint64_t)(pAccelerationStructures), (uint64_t)(queryType), (uint64_t)(queryPool), (uint64_t)(firstQuery)}; host_call(FN(commandBuffer, 389), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCompileDeferredNV(VkDevice device, VkPipeline pipeline, uint32_t shader) { uint64_t a[16] = {real(device), (uint64_t)(pipeline), (uint64_t)(shader)}; return (VkResult)host_call(FN(device, 390), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDescriptorSetLayoutSupportKHR(VkDevice device, const VkDescriptorSetLayoutCreateInfo* pCreateInfo, VkDescriptorSetLayoutSupport* pSupport) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), (uint64_t)(pSupport)}; host_call(FN(device, 391), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndirectCountKHR(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, VkBuffer countBuffer, VkDeviceSize countBufferOffset, uint32_t maxDrawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(countBuffer), (uint64_t)(countBufferOffset), (uint64_t)(maxDrawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 392), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndexedIndirectCountKHR(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, VkBuffer countBuffer, VkDeviceSize countBufferOffset, uint32_t maxDrawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(countBuffer), (uint64_t)(countBufferOffset), (uint64_t)(maxDrawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 393), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetMemoryHostPointerPropertiesEXT(VkDevice device, VkExternalMemoryHandleTypeFlagBits handleType, const void* pHostPointer, VkMemoryHostPointerPropertiesEXT* pMemoryHostPointerProperties) { uint64_t a[16] = {real(device), (uint64_t)(handleType), (uint64_t)(pHostPointer), (uint64_t)(pMemoryHostPointerProperties)}; return (VkResult)host_call(FN(device, 394), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWriteBufferMarkerAMD(VkCommandBuffer commandBuffer, VkPipelineStageFlagBits pipelineStage, VkBuffer dstBuffer, VkDeviceSize dstOffset, uint32_t marker) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pipelineStage), (uint64_t)(dstBuffer), (uint64_t)(dstOffset), (uint64_t)(marker)}; host_call(FN(commandBuffer, 395), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWriteBufferMarker2AMD(VkCommandBuffer commandBuffer, VkPipelineStageFlags2 stage, VkBuffer dstBuffer, VkDeviceSize dstOffset, uint32_t marker) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(stage), (uint64_t)(dstBuffer), (uint64_t)(dstOffset), (uint64_t)(marker)}; host_call(FN(commandBuffer, 396), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceCalibrateableTimeDomainsEXT(VkPhysicalDevice physicalDevice, uint32_t* pTimeDomainCount, VkTimeDomainKHR* pTimeDomains) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pTimeDomainCount), (uint64_t)(pTimeDomains)}; return (VkResult)host_call(FN(physicalDevice, 397), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetCalibratedTimestampsEXT(VkDevice device, uint32_t timestampCount, const VkCalibratedTimestampInfoKHR* pTimestampInfos, uint64_t* pTimestamps, uint64_t* pMaxDeviation) { uint64_t a[16] = {real(device), (uint64_t)(timestampCount), (uint64_t)(pTimestampInfos), (uint64_t)(pTimestamps), (uint64_t)(pMaxDeviation)}; return (VkResult)host_call(FN(device, 398), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawMeshTasksNV(VkCommandBuffer commandBuffer, uint32_t taskCount, uint32_t firstTask) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(taskCount), (uint64_t)(firstTask)}; host_call(FN(commandBuffer, 399), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawMeshTasksIndirectNV(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, uint32_t drawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(drawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 400), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawMeshTasksIndirectCountNV(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, VkBuffer countBuffer, VkDeviceSize countBufferOffset, uint32_t maxDrawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(countBuffer), (uint64_t)(countBufferOffset), (uint64_t)(maxDrawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 401), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetExclusiveScissorEnableNV(VkCommandBuffer commandBuffer, uint32_t firstExclusiveScissor, uint32_t exclusiveScissorCount, const VkBool32* pExclusiveScissorEnables) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstExclusiveScissor), (uint64_t)(exclusiveScissorCount), (uint64_t)(pExclusiveScissorEnables)}; host_call(FN(commandBuffer, 402), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetExclusiveScissorNV(VkCommandBuffer commandBuffer, uint32_t firstExclusiveScissor, uint32_t exclusiveScissorCount, const VkRect2D* pExclusiveScissors) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstExclusiveScissor), (uint64_t)(exclusiveScissorCount), (uint64_t)(pExclusiveScissors)}; host_call(FN(commandBuffer, 403), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetCheckpointNV(VkCommandBuffer commandBuffer, const void* pCheckpointMarker) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCheckpointMarker)}; host_call(FN(commandBuffer, 404), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetQueueCheckpointDataNV(VkQueue queue, uint32_t* pCheckpointDataCount, VkCheckpointDataNV* pCheckpointData) { uint64_t a[16] = {real(queue), (uint64_t)(pCheckpointDataCount), (uint64_t)(pCheckpointData)}; host_call(FN(queue, 405), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetQueueCheckpointData2NV(VkQueue queue, uint32_t* pCheckpointDataCount, VkCheckpointData2NV* pCheckpointData) { uint64_t a[16] = {real(queue), (uint64_t)(pCheckpointDataCount), (uint64_t)(pCheckpointData)}; host_call(FN(queue, 406), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetSemaphoreCounterValueKHR(VkDevice device, VkSemaphore semaphore, uint64_t* pValue) { uint64_t a[16] = {real(device), (uint64_t)(semaphore), (uint64_t)(pValue)}; return (VkResult)host_call(FN(device, 407), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkWaitSemaphoresKHR(VkDevice device, const VkSemaphoreWaitInfo* pWaitInfo, uint64_t timeout) { uint64_t a[16] = {real(device), (uint64_t)(pWaitInfo), (uint64_t)(timeout)}; return (VkResult)host_call(FN(device, 408), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkSignalSemaphoreKHR(VkDevice device, const VkSemaphoreSignalInfo* pSignalInfo) { uint64_t a[16] = {real(device), (uint64_t)(pSignalInfo)}; return (VkResult)host_call(FN(device, 409), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkInitializePerformanceApiINTEL(VkDevice device, const VkInitializePerformanceApiInfoINTEL* pInitializeInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInitializeInfo)}; return (VkResult)host_call(FN(device, 410), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkUninitializePerformanceApiINTEL(VkDevice device) { uint64_t a[16] = {real(device)}; host_call(FN(device, 411), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCmdSetPerformanceMarkerINTEL(VkCommandBuffer commandBuffer, const VkPerformanceMarkerInfoINTEL* pMarkerInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pMarkerInfo)}; return (VkResult)host_call(FN(commandBuffer, 412), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCmdSetPerformanceStreamMarkerINTEL(VkCommandBuffer commandBuffer, const VkPerformanceStreamMarkerInfoINTEL* pMarkerInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pMarkerInfo)}; return (VkResult)host_call(FN(commandBuffer, 413), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCmdSetPerformanceOverrideINTEL(VkCommandBuffer commandBuffer, const VkPerformanceOverrideInfoINTEL* pOverrideInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pOverrideInfo)}; return (VkResult)host_call(FN(commandBuffer, 414), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkAcquirePerformanceConfigurationINTEL(VkDevice device, const VkPerformanceConfigurationAcquireInfoINTEL* pAcquireInfo, VkPerformanceConfigurationINTEL* pConfiguration) { uint64_t a[16] = {real(device), (uint64_t)(pAcquireInfo), (uint64_t)(pConfiguration)}; return (VkResult)host_call(FN(device, 415), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkReleasePerformanceConfigurationINTEL(VkDevice device, VkPerformanceConfigurationINTEL configuration) { uint64_t a[16] = {real(device), (uint64_t)(configuration)}; return (VkResult)host_call(FN(device, 416), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkQueueSetPerformanceConfigurationINTEL(VkQueue queue, VkPerformanceConfigurationINTEL configuration) { uint64_t a[16] = {real(queue), (uint64_t)(configuration)}; return (VkResult)host_call(FN(queue, 417), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPerformanceParameterINTEL(VkDevice device, VkPerformanceParameterTypeINTEL parameter, VkPerformanceValueINTEL* pValue) { uint64_t a[16] = {real(device), (uint64_t)(parameter), (uint64_t)(pValue)}; return (VkResult)host_call(FN(device, 418), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceFragmentShadingRatesKHR(VkPhysicalDevice physicalDevice, uint32_t* pFragmentShadingRateCount, VkPhysicalDeviceFragmentShadingRateKHR* pFragmentShadingRates) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pFragmentShadingRateCount), (uint64_t)(pFragmentShadingRates)}; return (VkResult)host_call(FN(physicalDevice, 419), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetFragmentShadingRateKHR(VkCommandBuffer commandBuffer, const VkExtent2D* pFragmentSize, const VkFragmentShadingRateCombinerOpKHR combinerOps[2]) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pFragmentSize), (uint64_t)(combinerOps)}; host_call(FN(commandBuffer, 420), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetRenderingAttachmentLocationsKHR(VkCommandBuffer commandBuffer, const VkRenderingAttachmentLocationInfo* pLocationInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pLocationInfo)}; host_call(FN(commandBuffer, 421), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetRenderingInputAttachmentIndicesKHR(VkCommandBuffer commandBuffer, const VkRenderingInputAttachmentIndexInfo* pInputAttachmentIndexInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInputAttachmentIndexInfo)}; host_call(FN(commandBuffer, 422), a); }
static VKAPI_ATTR VkDeviceAddress VKAPI_CALL t_vkGetBufferDeviceAddressEXT(VkDevice device, const VkBufferDeviceAddressInfo* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (VkDeviceAddress)host_call(FN(device, 423), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceToolPropertiesEXT(VkPhysicalDevice physicalDevice, uint32_t* pToolCount, VkPhysicalDeviceToolProperties* pToolProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pToolCount), (uint64_t)(pToolProperties)}; return (VkResult)host_call(FN(physicalDevice, 424), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceCooperativeMatrixPropertiesNV(VkPhysicalDevice physicalDevice, uint32_t* pPropertyCount, VkCooperativeMatrixPropertiesNV* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pPropertyCount), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(physicalDevice, 425), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceSupportedFramebufferMixedSamplesCombinationsNV(VkPhysicalDevice physicalDevice, uint32_t* pCombinationCount, VkFramebufferMixedSamplesCombinationNV* pCombinations) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pCombinationCount), (uint64_t)(pCombinations)}; return (VkResult)host_call(FN(physicalDevice, 426), a); }
static VKAPI_ATTR VkDeviceAddress VKAPI_CALL t_vkGetBufferDeviceAddressKHR(VkDevice device, const VkBufferDeviceAddressInfo* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (VkDeviceAddress)host_call(FN(device, 427), a); }
static VKAPI_ATTR uint64_t VKAPI_CALL t_vkGetBufferOpaqueCaptureAddressKHR(VkDevice device, const VkBufferDeviceAddressInfo* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (uint64_t)host_call(FN(device, 428), a); }
static VKAPI_ATTR uint64_t VKAPI_CALL t_vkGetDeviceMemoryOpaqueCaptureAddressKHR(VkDevice device, const VkDeviceMemoryOpaqueCaptureAddressInfo* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (uint64_t)host_call(FN(device, 429), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetLineStippleEXT(VkCommandBuffer commandBuffer, uint32_t lineStippleFactor, uint16_t lineStipplePattern) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(lineStippleFactor), (uint64_t)(lineStipplePattern)}; host_call(FN(commandBuffer, 430), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkResetQueryPoolEXT(VkDevice device, VkQueryPool queryPool, uint32_t firstQuery, uint32_t queryCount) { uint64_t a[16] = {real(device), (uint64_t)(queryPool), (uint64_t)(firstQuery), (uint64_t)(queryCount)}; host_call(FN(device, 431), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetCullModeEXT(VkCommandBuffer commandBuffer, VkCullModeFlags cullMode) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(cullMode)}; host_call(FN(commandBuffer, 432), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetFrontFaceEXT(VkCommandBuffer commandBuffer, VkFrontFace frontFace) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(frontFace)}; host_call(FN(commandBuffer, 433), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetPrimitiveTopologyEXT(VkCommandBuffer commandBuffer, VkPrimitiveTopology primitiveTopology) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(primitiveTopology)}; host_call(FN(commandBuffer, 434), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetViewportWithCountEXT(VkCommandBuffer commandBuffer, uint32_t viewportCount, const VkViewport* pViewports) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(viewportCount), (uint64_t)(pViewports)}; host_call(FN(commandBuffer, 435), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetScissorWithCountEXT(VkCommandBuffer commandBuffer, uint32_t scissorCount, const VkRect2D* pScissors) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(scissorCount), (uint64_t)(pScissors)}; host_call(FN(commandBuffer, 436), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindVertexBuffers2EXT(VkCommandBuffer commandBuffer, uint32_t firstBinding, uint32_t bindingCount, const VkBuffer* pBuffers, const VkDeviceSize* pOffsets, const VkDeviceSize* pSizes, const VkDeviceSize* pStrides) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstBinding), (uint64_t)(bindingCount), (uint64_t)(pBuffers), (uint64_t)(pOffsets), (uint64_t)(pSizes), (uint64_t)(pStrides)}; host_call(FN(commandBuffer, 437), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthTestEnableEXT(VkCommandBuffer commandBuffer, VkBool32 depthTestEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthTestEnable)}; host_call(FN(commandBuffer, 438), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthWriteEnableEXT(VkCommandBuffer commandBuffer, VkBool32 depthWriteEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthWriteEnable)}; host_call(FN(commandBuffer, 439), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthCompareOpEXT(VkCommandBuffer commandBuffer, VkCompareOp depthCompareOp) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthCompareOp)}; host_call(FN(commandBuffer, 440), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthBoundsTestEnableEXT(VkCommandBuffer commandBuffer, VkBool32 depthBoundsTestEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthBoundsTestEnable)}; host_call(FN(commandBuffer, 441), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetStencilTestEnableEXT(VkCommandBuffer commandBuffer, VkBool32 stencilTestEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(stencilTestEnable)}; host_call(FN(commandBuffer, 442), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetStencilOpEXT(VkCommandBuffer commandBuffer, VkStencilFaceFlags faceMask, VkStencilOp failOp, VkStencilOp passOp, VkStencilOp depthFailOp, VkCompareOp compareOp) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(faceMask), (uint64_t)(failOp), (uint64_t)(passOp), (uint64_t)(depthFailOp), (uint64_t)(compareOp)}; host_call(FN(commandBuffer, 443), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateDeferredOperationKHR(VkDevice device, const VkAllocationCallbacks* pAllocator, VkDeferredOperationKHR* pDeferredOperation) { uint64_t a[16] = {real(device), 0, (uint64_t)(pDeferredOperation)}; return (VkResult)host_call(FN(device, 444), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyDeferredOperationKHR(VkDevice device, VkDeferredOperationKHR operation, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(operation), 0}; host_call(FN(device, 445), a); }
static VKAPI_ATTR uint32_t VKAPI_CALL t_vkGetDeferredOperationMaxConcurrencyKHR(VkDevice device, VkDeferredOperationKHR operation) { uint64_t a[16] = {real(device), (uint64_t)(operation)}; return (uint32_t)host_call(FN(device, 446), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetDeferredOperationResultKHR(VkDevice device, VkDeferredOperationKHR operation) { uint64_t a[16] = {real(device), (uint64_t)(operation)}; return (VkResult)host_call(FN(device, 447), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkDeferredOperationJoinKHR(VkDevice device, VkDeferredOperationKHR operation) { uint64_t a[16] = {real(device), (uint64_t)(operation)}; return (VkResult)host_call(FN(device, 448), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPipelineExecutablePropertiesKHR(VkDevice device, const VkPipelineInfoKHR* pPipelineInfo, uint32_t* pExecutableCount, VkPipelineExecutablePropertiesKHR* pProperties) { uint64_t a[16] = {real(device), (uint64_t)(pPipelineInfo), (uint64_t)(pExecutableCount), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(device, 449), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPipelineExecutableStatisticsKHR(VkDevice device, const VkPipelineExecutableInfoKHR* pExecutableInfo, uint32_t* pStatisticCount, VkPipelineExecutableStatisticKHR* pStatistics) { uint64_t a[16] = {real(device), (uint64_t)(pExecutableInfo), (uint64_t)(pStatisticCount), (uint64_t)(pStatistics)}; return (VkResult)host_call(FN(device, 450), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPipelineExecutableInternalRepresentationsKHR(VkDevice device, const VkPipelineExecutableInfoKHR* pExecutableInfo, uint32_t* pInternalRepresentationCount, VkPipelineExecutableInternalRepresentationKHR* pInternalRepresentations) { uint64_t a[16] = {real(device), (uint64_t)(pExecutableInfo), (uint64_t)(pInternalRepresentationCount), (uint64_t)(pInternalRepresentations)}; return (VkResult)host_call(FN(device, 451), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyMemoryToImageEXT(VkDevice device, const VkCopyMemoryToImageInfo* pCopyMemoryToImageInfo) { uint64_t a[16] = {real(device), (uint64_t)(pCopyMemoryToImageInfo)}; return (VkResult)host_call(FN(device, 452), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyImageToMemoryEXT(VkDevice device, const VkCopyImageToMemoryInfo* pCopyImageToMemoryInfo) { uint64_t a[16] = {real(device), (uint64_t)(pCopyImageToMemoryInfo)}; return (VkResult)host_call(FN(device, 453), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyImageToImageEXT(VkDevice device, const VkCopyImageToImageInfo* pCopyImageToImageInfo) { uint64_t a[16] = {real(device), (uint64_t)(pCopyImageToImageInfo)}; return (VkResult)host_call(FN(device, 454), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkTransitionImageLayoutEXT(VkDevice device, uint32_t transitionCount, const VkHostImageLayoutTransitionInfo* pTransitions) { uint64_t a[16] = {real(device), (uint64_t)(transitionCount), (uint64_t)(pTransitions)}; return (VkResult)host_call(FN(device, 455), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetImageSubresourceLayout2EXT(VkDevice device, VkImage image, const VkImageSubresource2* pSubresource, VkSubresourceLayout2* pLayout) { uint64_t a[16] = {real(device), (uint64_t)(image), (uint64_t)(pSubresource), (uint64_t)(pLayout)}; host_call(FN(device, 456), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkMapMemory2KHR(VkDevice device, const VkMemoryMapInfo* pMemoryMapInfo, void** ppData) { uint64_t a[16] = {real(device), (uint64_t)(pMemoryMapInfo), (uint64_t)(ppData)}; return (VkResult)host_call(FN(device, 457), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkUnmapMemory2KHR(VkDevice device, const VkMemoryUnmapInfo* pMemoryUnmapInfo) { uint64_t a[16] = {real(device), (uint64_t)(pMemoryUnmapInfo)}; return (VkResult)host_call(FN(device, 458), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetGeneratedCommandsMemoryRequirementsNV(VkDevice device, const VkGeneratedCommandsMemoryRequirementsInfoNV* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 459), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPreprocessGeneratedCommandsNV(VkCommandBuffer commandBuffer, const VkGeneratedCommandsInfoNV* pGeneratedCommandsInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pGeneratedCommandsInfo)}; host_call(FN(commandBuffer, 460), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdExecuteGeneratedCommandsNV(VkCommandBuffer commandBuffer, VkBool32 isPreprocessed, const VkGeneratedCommandsInfoNV* pGeneratedCommandsInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(isPreprocessed), (uint64_t)(pGeneratedCommandsInfo)}; host_call(FN(commandBuffer, 461), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindPipelineShaderGroupNV(VkCommandBuffer commandBuffer, VkPipelineBindPoint pipelineBindPoint, VkPipeline pipeline, uint32_t groupIndex) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pipelineBindPoint), (uint64_t)(pipeline), (uint64_t)(groupIndex)}; host_call(FN(commandBuffer, 462), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateIndirectCommandsLayoutNV(VkDevice device, const VkIndirectCommandsLayoutCreateInfoNV* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkIndirectCommandsLayoutNV* pIndirectCommandsLayout) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pIndirectCommandsLayout)}; return (VkResult)host_call(FN(device, 463), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyIndirectCommandsLayoutNV(VkDevice device, VkIndirectCommandsLayoutNV indirectCommandsLayout, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(indirectCommandsLayout), 0}; host_call(FN(device, 464), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthBias2EXT(VkCommandBuffer commandBuffer, const VkDepthBiasInfoEXT* pDepthBiasInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pDepthBiasInfo)}; host_call(FN(commandBuffer, 465), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreatePrivateDataSlotEXT(VkDevice device, const VkPrivateDataSlotCreateInfo* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkPrivateDataSlot* pPrivateDataSlot) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pPrivateDataSlot)}; return (VkResult)host_call(FN(device, 466), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyPrivateDataSlotEXT(VkDevice device, VkPrivateDataSlot privateDataSlot, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(privateDataSlot), 0}; host_call(FN(device, 467), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkSetPrivateDataEXT(VkDevice device, VkObjectType objectType, uint64_t objectHandle, VkPrivateDataSlot privateDataSlot, uint64_t data) { uint64_t a[16] = {real(device), (uint64_t)(objectType), (uint64_t)(objectHandle), (uint64_t)(privateDataSlot), (uint64_t)(data)}; return (VkResult)host_call(FN(device, 468), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPrivateDataEXT(VkDevice device, VkObjectType objectType, uint64_t objectHandle, VkPrivateDataSlot privateDataSlot, uint64_t* pData) { uint64_t a[16] = {real(device), (uint64_t)(objectType), (uint64_t)(objectHandle), (uint64_t)(privateDataSlot), (uint64_t)(pData)}; host_call(FN(device, 469), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceVideoEncodeQualityLevelPropertiesKHR(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceVideoEncodeQualityLevelInfoKHR* pQualityLevelInfo, VkVideoEncodeQualityLevelPropertiesKHR* pQualityLevelProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pQualityLevelInfo), (uint64_t)(pQualityLevelProperties)}; return (VkResult)host_call(FN(physicalDevice, 470), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetEncodedVideoSessionParametersKHR(VkDevice device, const VkVideoEncodeSessionParametersGetInfoKHR* pVideoSessionParametersInfo, VkVideoEncodeSessionParametersFeedbackInfoKHR* pFeedbackInfo, size_t* pDataSize, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pVideoSessionParametersInfo), (uint64_t)(pFeedbackInfo), (uint64_t)(pDataSize), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 471), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEncodeVideoKHR(VkCommandBuffer commandBuffer, const VkVideoEncodeInfoKHR* pEncodeInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pEncodeInfo)}; host_call(FN(commandBuffer, 472), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkQueueSetPerfHintQCOM(VkQueue queue, const VkPerfHintInfoQCOM* pPerfHintInfo) { uint64_t a[16] = {real(queue), (uint64_t)(pPerfHintInfo)}; return (VkResult)host_call(FN(queue, 473), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDispatchTileQCOM(VkCommandBuffer commandBuffer, const VkDispatchTileInfoQCOM* pDispatchTileInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pDispatchTileInfo)}; host_call(FN(commandBuffer, 474), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginPerTileExecutionQCOM(VkCommandBuffer commandBuffer, const VkPerTileBeginInfoQCOM* pPerTileBeginInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pPerTileBeginInfo)}; host_call(FN(commandBuffer, 475), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndPerTileExecutionQCOM(VkCommandBuffer commandBuffer, const VkPerTileEndInfoQCOM* pPerTileEndInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pPerTileEndInfo)}; host_call(FN(commandBuffer, 476), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetEvent2KHR(VkCommandBuffer commandBuffer, VkEvent event, const VkDependencyInfo* pDependencyInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(event), (uint64_t)(pDependencyInfo)}; host_call(FN(commandBuffer, 477), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdResetEvent2KHR(VkCommandBuffer commandBuffer, VkEvent event, VkPipelineStageFlags2 stageMask) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(event), (uint64_t)(stageMask)}; host_call(FN(commandBuffer, 478), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWaitEvents2KHR(VkCommandBuffer commandBuffer, uint32_t eventCount, const VkEvent* pEvents, const VkDependencyInfo* pDependencyInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(eventCount), (uint64_t)(pEvents), (uint64_t)(pDependencyInfos)}; host_call(FN(commandBuffer, 479), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPipelineBarrier2KHR(VkCommandBuffer commandBuffer, const VkDependencyInfo* pDependencyInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pDependencyInfo)}; host_call(FN(commandBuffer, 480), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWriteTimestamp2KHR(VkCommandBuffer commandBuffer, VkPipelineStageFlags2 stage, VkQueryPool queryPool, uint32_t query) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(stage), (uint64_t)(queryPool), (uint64_t)(query)}; host_call(FN(commandBuffer, 481), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDescriptorSetLayoutSizeEXT(VkDevice device, VkDescriptorSetLayout layout, VkDeviceSize* pLayoutSizeInBytes) { uint64_t a[16] = {real(device), (uint64_t)(layout), (uint64_t)(pLayoutSizeInBytes)}; host_call(FN(device, 483), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDescriptorSetLayoutBindingOffsetEXT(VkDevice device, VkDescriptorSetLayout layout, uint32_t binding, VkDeviceSize* pOffset) { uint64_t a[16] = {real(device), (uint64_t)(layout), (uint64_t)(binding), (uint64_t)(pOffset)}; host_call(FN(device, 484), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDescriptorEXT(VkDevice device, const VkDescriptorGetInfoEXT* pDescriptorInfo, size_t dataSize, void* pDescriptor) { uint64_t a[16] = {real(device), (uint64_t)(pDescriptorInfo), (uint64_t)(dataSize), (uint64_t)(pDescriptor)}; host_call(FN(device, 485), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindDescriptorBuffersEXT(VkCommandBuffer commandBuffer, uint32_t bufferCount, const VkDescriptorBufferBindingInfoEXT* pBindingInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(bufferCount), (uint64_t)(pBindingInfos)}; host_call(FN(commandBuffer, 486), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDescriptorBufferOffsetsEXT(VkCommandBuffer commandBuffer, VkPipelineBindPoint pipelineBindPoint, VkPipelineLayout layout, uint32_t firstSet, uint32_t setCount, const uint32_t* pBufferIndices, const VkDeviceSize* pOffsets) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pipelineBindPoint), (uint64_t)(layout), (uint64_t)(firstSet), (uint64_t)(setCount), (uint64_t)(pBufferIndices), (uint64_t)(pOffsets)}; host_call(FN(commandBuffer, 487), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindDescriptorBufferEmbeddedSamplersEXT(VkCommandBuffer commandBuffer, VkPipelineBindPoint pipelineBindPoint, VkPipelineLayout layout, uint32_t set) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pipelineBindPoint), (uint64_t)(layout), (uint64_t)(set)}; host_call(FN(commandBuffer, 488), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetBufferOpaqueCaptureDescriptorDataEXT(VkDevice device, const VkBufferCaptureDescriptorDataInfoEXT* pInfo, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 489), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetImageOpaqueCaptureDescriptorDataEXT(VkDevice device, const VkImageCaptureDescriptorDataInfoEXT* pInfo, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 490), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetImageViewOpaqueCaptureDescriptorDataEXT(VkDevice device, const VkImageViewCaptureDescriptorDataInfoEXT* pInfo, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 491), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetSamplerOpaqueCaptureDescriptorDataEXT(VkDevice device, const VkSamplerCaptureDescriptorDataInfoEXT* pInfo, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 492), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetAccelerationStructureOpaqueCaptureDescriptorDataEXT(VkDevice device, const VkAccelerationStructureCaptureDescriptorDataInfoEXT* pInfo, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 493), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindIndexBuffer3KHR(VkCommandBuffer commandBuffer, const VkBindIndexBuffer3InfoKHR* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 494), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindVertexBuffers3KHR(VkCommandBuffer commandBuffer, uint32_t firstBinding, uint32_t bindingCount, const VkBindVertexBuffer3InfoKHR* pBindingInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstBinding), (uint64_t)(bindingCount), (uint64_t)(pBindingInfos)}; host_call(FN(commandBuffer, 495), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndirect2KHR(VkCommandBuffer commandBuffer, const VkDrawIndirect2InfoKHR* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 496), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndexedIndirect2KHR(VkCommandBuffer commandBuffer, const VkDrawIndirect2InfoKHR* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 497), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDispatchIndirect2KHR(VkCommandBuffer commandBuffer, const VkDispatchIndirect2InfoKHR* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 498), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyMemoryKHR(VkCommandBuffer commandBuffer, const VkCopyDeviceMemoryInfoKHR* pCopyMemoryInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyMemoryInfo)}; host_call(FN(commandBuffer, 499), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyMemoryToImageKHR(VkCommandBuffer commandBuffer, const VkCopyDeviceMemoryImageInfoKHR* pCopyMemoryInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyMemoryInfo)}; host_call(FN(commandBuffer, 500), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyImageToMemoryKHR(VkCommandBuffer commandBuffer, const VkCopyDeviceMemoryImageInfoKHR* pCopyMemoryInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyMemoryInfo)}; host_call(FN(commandBuffer, 501), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdUpdateMemoryKHR(VkCommandBuffer commandBuffer, const VkDeviceAddressRangeKHR* pDstRange, VkAddressCommandFlagsKHR dstFlags, VkDeviceSize dataSize, const void* pData) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pDstRange), (uint64_t)(dstFlags), (uint64_t)(dataSize), (uint64_t)(pData)}; host_call(FN(commandBuffer, 502), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdFillMemoryKHR(VkCommandBuffer commandBuffer, const VkDeviceAddressRangeKHR* pDstRange, VkAddressCommandFlagsKHR dstFlags, uint32_t data) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pDstRange), (uint64_t)(dstFlags), (uint64_t)(data)}; host_call(FN(commandBuffer, 503), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyQueryPoolResultsToMemoryKHR(VkCommandBuffer commandBuffer, VkQueryPool queryPool, uint32_t firstQuery, uint32_t queryCount, const VkStridedDeviceAddressRangeKHR* pDstRange, VkAddressCommandFlagsKHR dstFlags, VkQueryResultFlags queryResultFlags) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(queryPool), (uint64_t)(firstQuery), (uint64_t)(queryCount), (uint64_t)(pDstRange), (uint64_t)(dstFlags), (uint64_t)(queryResultFlags)}; host_call(FN(commandBuffer, 504), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndirectCount2KHR(VkCommandBuffer commandBuffer, const VkDrawIndirectCount2InfoKHR* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 505), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndexedIndirectCount2KHR(VkCommandBuffer commandBuffer, const VkDrawIndirectCount2InfoKHR* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 506), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginConditionalRendering2EXT(VkCommandBuffer commandBuffer, const VkConditionalRenderingBeginInfo2EXT* pConditionalRenderingBegin) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pConditionalRenderingBegin)}; host_call(FN(commandBuffer, 507), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindTransformFeedbackBuffers2EXT(VkCommandBuffer commandBuffer, uint32_t firstBinding, uint32_t bindingCount, const VkBindTransformFeedbackBuffer2InfoEXT* pBindingInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstBinding), (uint64_t)(bindingCount), (uint64_t)(pBindingInfos)}; host_call(FN(commandBuffer, 508), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginTransformFeedback2EXT(VkCommandBuffer commandBuffer, uint32_t firstCounterRange, uint32_t counterRangeCount, const VkBindTransformFeedbackBuffer2InfoEXT* pCounterInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstCounterRange), (uint64_t)(counterRangeCount), (uint64_t)(pCounterInfos)}; host_call(FN(commandBuffer, 509), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndTransformFeedback2EXT(VkCommandBuffer commandBuffer, uint32_t firstCounterRange, uint32_t counterRangeCount, const VkBindTransformFeedbackBuffer2InfoEXT* pCounterInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstCounterRange), (uint64_t)(counterRangeCount), (uint64_t)(pCounterInfos)}; host_call(FN(commandBuffer, 510), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawIndirectByteCount2EXT(VkCommandBuffer commandBuffer, uint32_t instanceCount, uint32_t firstInstance, const VkBindTransformFeedbackBuffer2InfoEXT* pCounterInfo, uint32_t counterOffset, uint32_t vertexStride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(instanceCount), (uint64_t)(firstInstance), (uint64_t)(pCounterInfo), (uint64_t)(counterOffset), (uint64_t)(vertexStride)}; host_call(FN(commandBuffer, 511), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawMeshTasksIndirect2EXT(VkCommandBuffer commandBuffer, const VkDrawIndirect2InfoKHR* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 512), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawMeshTasksIndirectCount2EXT(VkCommandBuffer commandBuffer, const VkDrawIndirectCount2InfoKHR* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 513), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWriteMarkerToMemoryAMD(VkCommandBuffer commandBuffer, const VkMemoryMarkerInfoAMD* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 514), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateAccelerationStructure2KHR(VkDevice device, const VkAccelerationStructureCreateInfo2KHR* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkAccelerationStructureKHR* pAccelerationStructure) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pAccelerationStructure)}; return (VkResult)host_call(FN(device, 515), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetFragmentShadingRateEnumNV(VkCommandBuffer commandBuffer, VkFragmentShadingRateNV shadingRate, const VkFragmentShadingRateCombinerOpKHR combinerOps[2]) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(shadingRate), (uint64_t)(combinerOps)}; host_call(FN(commandBuffer, 516), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawMeshTasksEXT(VkCommandBuffer commandBuffer, uint32_t groupCountX, uint32_t groupCountY, uint32_t groupCountZ) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(groupCountX), (uint64_t)(groupCountY), (uint64_t)(groupCountZ)}; host_call(FN(commandBuffer, 517), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawMeshTasksIndirectEXT(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, uint32_t drawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(drawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 518), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawMeshTasksIndirectCountEXT(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, VkBuffer countBuffer, VkDeviceSize countBufferOffset, uint32_t maxDrawCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(countBuffer), (uint64_t)(countBufferOffset), (uint64_t)(maxDrawCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 519), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyBuffer2KHR(VkCommandBuffer commandBuffer, const VkCopyBufferInfo2* pCopyBufferInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyBufferInfo)}; host_call(FN(commandBuffer, 520), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyImage2KHR(VkCommandBuffer commandBuffer, const VkCopyImageInfo2* pCopyImageInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyImageInfo)}; host_call(FN(commandBuffer, 521), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyBufferToImage2KHR(VkCommandBuffer commandBuffer, const VkCopyBufferToImageInfo2* pCopyBufferToImageInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyBufferToImageInfo)}; host_call(FN(commandBuffer, 522), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyImageToBuffer2KHR(VkCommandBuffer commandBuffer, const VkCopyImageToBufferInfo2* pCopyImageToBufferInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyImageToBufferInfo)}; host_call(FN(commandBuffer, 523), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBlitImage2KHR(VkCommandBuffer commandBuffer, const VkBlitImageInfo2* pBlitImageInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pBlitImageInfo)}; host_call(FN(commandBuffer, 524), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdResolveImage2KHR(VkCommandBuffer commandBuffer, const VkResolveImageInfo2* pResolveImageInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pResolveImageInfo)}; host_call(FN(commandBuffer, 525), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetDeviceFaultInfoEXT(VkDevice device, VkDeviceFaultCountsEXT* pFaultCounts, VkDeviceFaultInfoEXT* pFaultInfo) { uint64_t a[16] = {real(device), (uint64_t)(pFaultCounts), (uint64_t)(pFaultInfo)}; return (VkResult)host_call(FN(device, 526), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetVertexInputEXT(VkCommandBuffer commandBuffer, uint32_t vertexBindingDescriptionCount, const VkVertexInputBindingDescription2EXT* pVertexBindingDescriptions, uint32_t vertexAttributeDescriptionCount, const VkVertexInputAttributeDescription2EXT* pVertexAttributeDescriptions) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(vertexBindingDescriptionCount), (uint64_t)(pVertexBindingDescriptions), (uint64_t)(vertexAttributeDescriptionCount), (uint64_t)(pVertexAttributeDescriptions)}; host_call(FN(commandBuffer, 527), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetDeviceSubpassShadingMaxWorkgroupSizeHUAWEI(VkDevice device, VkRenderPass renderpass, VkExtent2D* pMaxWorkgroupSize) { uint64_t a[16] = {real(device), (uint64_t)(renderpass), (uint64_t)(pMaxWorkgroupSize)}; return (VkResult)host_call(FN(device, 528), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSubpassShadingHUAWEI(VkCommandBuffer commandBuffer) { uint64_t a[16] = {real(commandBuffer)}; host_call(FN(commandBuffer, 529), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindInvocationMaskHUAWEI(VkCommandBuffer commandBuffer, VkImageView imageView, VkImageLayout imageLayout) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(imageView), (uint64_t)(imageLayout)}; host_call(FN(commandBuffer, 530), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetMemoryRemoteAddressNV(VkDevice device, const VkMemoryGetRemoteAddressInfoNV* pMemoryGetRemoteAddressInfo, VkRemoteAddressNV* pAddress) { uint64_t a[16] = {real(device), (uint64_t)(pMemoryGetRemoteAddressInfo), (uint64_t)(pAddress)}; return (VkResult)host_call(FN(device, 531), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPipelinePropertiesEXT(VkDevice device, const VkPipelineInfoKHR* pPipelineInfo, VkBaseOutStructure* pPipelineProperties) { uint64_t a[16] = {real(device), (uint64_t)(pPipelineInfo), (uint64_t)(pPipelineProperties)}; return (VkResult)host_call(FN(device, 532), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetPatchControlPointsEXT(VkCommandBuffer commandBuffer, uint32_t patchControlPoints) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(patchControlPoints)}; host_call(FN(commandBuffer, 533), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetRasterizerDiscardEnableEXT(VkCommandBuffer commandBuffer, VkBool32 rasterizerDiscardEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(rasterizerDiscardEnable)}; host_call(FN(commandBuffer, 534), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthBiasEnableEXT(VkCommandBuffer commandBuffer, VkBool32 depthBiasEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthBiasEnable)}; host_call(FN(commandBuffer, 535), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetLogicOpEXT(VkCommandBuffer commandBuffer, VkLogicOp logicOp) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(logicOp)}; host_call(FN(commandBuffer, 536), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetPrimitiveRestartEnableEXT(VkCommandBuffer commandBuffer, VkBool32 primitiveRestartEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(primitiveRestartEnable)}; host_call(FN(commandBuffer, 537), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetColorWriteEnableEXT(VkCommandBuffer commandBuffer, uint32_t attachmentCount, const VkBool32* pColorWriteEnables) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(attachmentCount), (uint64_t)(pColorWriteEnables)}; host_call(FN(commandBuffer, 538), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdTraceRaysIndirect2KHR(VkCommandBuffer commandBuffer, VkDeviceAddress indirectDeviceAddress) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(indirectDeviceAddress)}; host_call(FN(commandBuffer, 539), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawMultiEXT(VkCommandBuffer commandBuffer, uint32_t drawCount, const VkMultiDrawInfoEXT* pVertexInfo, uint32_t instanceCount, uint32_t firstInstance, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(drawCount), (uint64_t)(pVertexInfo), (uint64_t)(instanceCount), (uint64_t)(firstInstance), (uint64_t)(stride)}; host_call(FN(commandBuffer, 540), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawMultiIndexedEXT(VkCommandBuffer commandBuffer, uint32_t drawCount, const VkMultiDrawIndexedInfoEXT* pIndexInfo, uint32_t instanceCount, uint32_t firstInstance, uint32_t stride, const int32_t* pVertexOffset) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(drawCount), (uint64_t)(pIndexInfo), (uint64_t)(instanceCount), (uint64_t)(firstInstance), (uint64_t)(stride), (uint64_t)(pVertexOffset)}; host_call(FN(commandBuffer, 541), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateMicromapEXT(VkDevice device, const VkMicromapCreateInfoEXT* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkMicromapEXT* pMicromap) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pMicromap)}; return (VkResult)host_call(FN(device, 542), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyMicromapEXT(VkDevice device, VkMicromapEXT micromap, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(micromap), 0}; host_call(FN(device, 543), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBuildMicromapsEXT(VkCommandBuffer commandBuffer, uint32_t infoCount, const VkMicromapBuildInfoEXT* pInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(infoCount), (uint64_t)(pInfos)}; host_call(FN(commandBuffer, 544), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBuildMicromapsEXT(VkDevice device, VkDeferredOperationKHR deferredOperation, uint32_t infoCount, const VkMicromapBuildInfoEXT* pInfos) { uint64_t a[16] = {real(device), (uint64_t)(deferredOperation), (uint64_t)(infoCount), (uint64_t)(pInfos)}; return (VkResult)host_call(FN(device, 545), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyMicromapEXT(VkDevice device, VkDeferredOperationKHR deferredOperation, const VkCopyMicromapInfoEXT* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(deferredOperation), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 546), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyMicromapToMemoryEXT(VkDevice device, VkDeferredOperationKHR deferredOperation, const VkCopyMicromapToMemoryInfoEXT* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(deferredOperation), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 547), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCopyMemoryToMicromapEXT(VkDevice device, VkDeferredOperationKHR deferredOperation, const VkCopyMemoryToMicromapInfoEXT* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(deferredOperation), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 548), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkWriteMicromapsPropertiesEXT(VkDevice device, uint32_t micromapCount, const VkMicromapEXT* pMicromaps, VkQueryType queryType, size_t dataSize, void* pData, size_t stride) { uint64_t a[16] = {real(device), (uint64_t)(micromapCount), (uint64_t)(pMicromaps), (uint64_t)(queryType), (uint64_t)(dataSize), (uint64_t)(pData), (uint64_t)(stride)}; return (VkResult)host_call(FN(device, 549), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyMicromapEXT(VkCommandBuffer commandBuffer, const VkCopyMicromapInfoEXT* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 550), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyMicromapToMemoryEXT(VkCommandBuffer commandBuffer, const VkCopyMicromapToMemoryInfoEXT* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 551), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyMemoryToMicromapEXT(VkCommandBuffer commandBuffer, const VkCopyMemoryToMicromapInfoEXT* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 552), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdWriteMicromapsPropertiesEXT(VkCommandBuffer commandBuffer, uint32_t micromapCount, const VkMicromapEXT* pMicromaps, VkQueryType queryType, VkQueryPool queryPool, uint32_t firstQuery) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(micromapCount), (uint64_t)(pMicromaps), (uint64_t)(queryType), (uint64_t)(queryPool), (uint64_t)(firstQuery)}; host_call(FN(commandBuffer, 553), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceMicromapCompatibilityEXT(VkDevice device, const VkMicromapVersionInfoEXT* pVersionInfo, VkAccelerationStructureCompatibilityKHR* pCompatibility) { uint64_t a[16] = {real(device), (uint64_t)(pVersionInfo), (uint64_t)(pCompatibility)}; host_call(FN(device, 554), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetMicromapBuildSizesEXT(VkDevice device, VkAccelerationStructureBuildTypeKHR buildType, const VkMicromapBuildInfoEXT* pBuildInfo, VkMicromapBuildSizesInfoEXT* pSizeInfo) { uint64_t a[16] = {real(device), (uint64_t)(buildType), (uint64_t)(pBuildInfo), (uint64_t)(pSizeInfo)}; host_call(FN(device, 555), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawClusterHUAWEI(VkCommandBuffer commandBuffer, uint32_t groupCountX, uint32_t groupCountY, uint32_t groupCountZ) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(groupCountX), (uint64_t)(groupCountY), (uint64_t)(groupCountZ)}; host_call(FN(commandBuffer, 556), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDrawClusterIndirectHUAWEI(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset)}; host_call(FN(commandBuffer, 557), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkSetDeviceMemoryPriorityEXT(VkDevice device, VkDeviceMemory memory, float priority) { uint64_t a[16] = {real(device), (uint64_t)(memory), float_bits(priority)}; host_call(FN(device, 558), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceBufferMemoryRequirementsKHR(VkDevice device, const VkDeviceBufferMemoryRequirements* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 559), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceImageMemoryRequirementsKHR(VkDevice device, const VkDeviceImageMemoryRequirements* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 560), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceImageSparseMemoryRequirementsKHR(VkDevice device, const VkDeviceImageMemoryRequirements* pInfo, uint32_t* pSparseMemoryRequirementCount, VkSparseImageMemoryRequirements2* pSparseMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pSparseMemoryRequirementCount), (uint64_t)(pSparseMemoryRequirements)}; host_call(FN(device, 561), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDispatchParametersARM(VkCommandBuffer commandBuffer, const VkDispatchParametersARM* pDispatchParameters) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pDispatchParameters)}; host_call(FN(commandBuffer, 562), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDescriptorSetLayoutHostMappingInfoVALVE(VkDevice device, const VkDescriptorSetBindingReferenceVALVE* pBindingReference, VkDescriptorSetLayoutHostMappingInfoVALVE* pHostMapping) { uint64_t a[16] = {real(device), (uint64_t)(pBindingReference), (uint64_t)(pHostMapping)}; host_call(FN(device, 563), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDescriptorSetHostMappingVALVE(VkDevice device, VkDescriptorSet descriptorSet, void** ppData) { uint64_t a[16] = {real(device), (uint64_t)(descriptorSet), (uint64_t)(ppData)}; host_call(FN(device, 564), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyMemoryIndirectNV(VkCommandBuffer commandBuffer, VkDeviceAddress copyBufferAddress, uint32_t copyCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(copyBufferAddress), (uint64_t)(copyCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 565), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyMemoryToImageIndirectNV(VkCommandBuffer commandBuffer, VkDeviceAddress copyBufferAddress, uint32_t copyCount, uint32_t stride, VkImage dstImage, VkImageLayout dstImageLayout, const VkImageSubresourceLayers* pImageSubresources) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(copyBufferAddress), (uint64_t)(copyCount), (uint64_t)(stride), (uint64_t)(dstImage), (uint64_t)(dstImageLayout), (uint64_t)(pImageSubresources)}; host_call(FN(commandBuffer, 566), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDecompressMemoryNV(VkCommandBuffer commandBuffer, uint32_t decompressRegionCount, const VkDecompressMemoryRegionNV* pDecompressMemoryRegions) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(decompressRegionCount), (uint64_t)(pDecompressMemoryRegions)}; host_call(FN(commandBuffer, 567), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDecompressMemoryIndirectCountNV(VkCommandBuffer commandBuffer, VkDeviceAddress indirectCommandsAddress, VkDeviceAddress indirectCommandsCountAddress, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(indirectCommandsAddress), (uint64_t)(indirectCommandsCountAddress), (uint64_t)(stride)}; host_call(FN(commandBuffer, 568), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPipelineIndirectMemoryRequirementsNV(VkDevice device, const VkComputePipelineCreateInfo* pCreateInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 569), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdUpdatePipelineIndirectBufferNV(VkCommandBuffer commandBuffer, VkPipelineBindPoint pipelineBindPoint, VkPipeline pipeline) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pipelineBindPoint), (uint64_t)(pipeline)}; host_call(FN(commandBuffer, 570), a); }
static VKAPI_ATTR VkDeviceAddress VKAPI_CALL t_vkGetPipelineIndirectDeviceAddressNV(VkDevice device, const VkPipelineIndirectDeviceAddressInfoNV* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (VkDeviceAddress)host_call(FN(device, 571), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetApplicationDriverStateDataNV(VkPhysicalDevice physicalDevice, size_t* pDataSize, void* pData) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pDataSize), (uint64_t)(pData)}; return (VkResult)host_call(FN(physicalDevice, 572), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkRestoreApplicationDriverStateNV(VkPhysicalDevice physicalDevice, const VkApplicationDriverStateRestoreInfoNV* pRestoreInfo) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pRestoreInfo)}; return (VkResult)host_call(FN(physicalDevice, 573), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthClampEnableEXT(VkCommandBuffer commandBuffer, VkBool32 depthClampEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthClampEnable)}; host_call(FN(commandBuffer, 574), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetPolygonModeEXT(VkCommandBuffer commandBuffer, VkPolygonMode polygonMode) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(polygonMode)}; host_call(FN(commandBuffer, 575), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetRasterizationSamplesEXT(VkCommandBuffer commandBuffer, VkSampleCountFlagBits rasterizationSamples) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(rasterizationSamples)}; host_call(FN(commandBuffer, 576), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetSampleMaskEXT(VkCommandBuffer commandBuffer, VkSampleCountFlagBits samples, const VkSampleMask* pSampleMask) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(samples), (uint64_t)(pSampleMask)}; host_call(FN(commandBuffer, 577), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetAlphaToCoverageEnableEXT(VkCommandBuffer commandBuffer, VkBool32 alphaToCoverageEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(alphaToCoverageEnable)}; host_call(FN(commandBuffer, 578), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetAlphaToOneEnableEXT(VkCommandBuffer commandBuffer, VkBool32 alphaToOneEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(alphaToOneEnable)}; host_call(FN(commandBuffer, 579), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetLogicOpEnableEXT(VkCommandBuffer commandBuffer, VkBool32 logicOpEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(logicOpEnable)}; host_call(FN(commandBuffer, 580), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetColorBlendEnableEXT(VkCommandBuffer commandBuffer, uint32_t firstAttachment, uint32_t attachmentCount, const VkBool32* pColorBlendEnables) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstAttachment), (uint64_t)(attachmentCount), (uint64_t)(pColorBlendEnables)}; host_call(FN(commandBuffer, 581), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetColorBlendEquationEXT(VkCommandBuffer commandBuffer, uint32_t firstAttachment, uint32_t attachmentCount, const VkColorBlendEquationEXT* pColorBlendEquations) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstAttachment), (uint64_t)(attachmentCount), (uint64_t)(pColorBlendEquations)}; host_call(FN(commandBuffer, 582), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetColorWriteMaskEXT(VkCommandBuffer commandBuffer, uint32_t firstAttachment, uint32_t attachmentCount, const VkColorComponentFlags* pColorWriteMasks) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstAttachment), (uint64_t)(attachmentCount), (uint64_t)(pColorWriteMasks)}; host_call(FN(commandBuffer, 583), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetTessellationDomainOriginEXT(VkCommandBuffer commandBuffer, VkTessellationDomainOrigin domainOrigin) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(domainOrigin)}; host_call(FN(commandBuffer, 584), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetRasterizationStreamEXT(VkCommandBuffer commandBuffer, uint32_t rasterizationStream) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(rasterizationStream)}; host_call(FN(commandBuffer, 585), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetConservativeRasterizationModeEXT(VkCommandBuffer commandBuffer, VkConservativeRasterizationModeEXT conservativeRasterizationMode) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(conservativeRasterizationMode)}; host_call(FN(commandBuffer, 586), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetExtraPrimitiveOverestimationSizeEXT(VkCommandBuffer commandBuffer, float extraPrimitiveOverestimationSize) { uint64_t a[16] = {real(commandBuffer), float_bits(extraPrimitiveOverestimationSize)}; host_call(FN(commandBuffer, 587), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthClipEnableEXT(VkCommandBuffer commandBuffer, VkBool32 depthClipEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthClipEnable)}; host_call(FN(commandBuffer, 588), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetSampleLocationsEnableEXT(VkCommandBuffer commandBuffer, VkBool32 sampleLocationsEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(sampleLocationsEnable)}; host_call(FN(commandBuffer, 589), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetColorBlendAdvancedEXT(VkCommandBuffer commandBuffer, uint32_t firstAttachment, uint32_t attachmentCount, const VkColorBlendAdvancedEXT* pColorBlendAdvanced) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstAttachment), (uint64_t)(attachmentCount), (uint64_t)(pColorBlendAdvanced)}; host_call(FN(commandBuffer, 590), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetProvokingVertexModeEXT(VkCommandBuffer commandBuffer, VkProvokingVertexModeEXT provokingVertexMode) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(provokingVertexMode)}; host_call(FN(commandBuffer, 591), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetLineRasterizationModeEXT(VkCommandBuffer commandBuffer, VkLineRasterizationModeEXT lineRasterizationMode) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(lineRasterizationMode)}; host_call(FN(commandBuffer, 592), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetLineStippleEnableEXT(VkCommandBuffer commandBuffer, VkBool32 stippledLineEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(stippledLineEnable)}; host_call(FN(commandBuffer, 593), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthClipNegativeOneToOneEXT(VkCommandBuffer commandBuffer, VkBool32 negativeOneToOne) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(negativeOneToOne)}; host_call(FN(commandBuffer, 594), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetViewportWScalingEnableNV(VkCommandBuffer commandBuffer, VkBool32 viewportWScalingEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(viewportWScalingEnable)}; host_call(FN(commandBuffer, 595), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetViewportSwizzleNV(VkCommandBuffer commandBuffer, uint32_t firstViewport, uint32_t viewportCount, const VkViewportSwizzleNV* pViewportSwizzles) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(firstViewport), (uint64_t)(viewportCount), (uint64_t)(pViewportSwizzles)}; host_call(FN(commandBuffer, 596), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetCoverageToColorEnableNV(VkCommandBuffer commandBuffer, VkBool32 coverageToColorEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(coverageToColorEnable)}; host_call(FN(commandBuffer, 597), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetCoverageToColorLocationNV(VkCommandBuffer commandBuffer, uint32_t coverageToColorLocation) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(coverageToColorLocation)}; host_call(FN(commandBuffer, 598), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetCoverageModulationModeNV(VkCommandBuffer commandBuffer, VkCoverageModulationModeNV coverageModulationMode) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(coverageModulationMode)}; host_call(FN(commandBuffer, 599), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetCoverageModulationTableEnableNV(VkCommandBuffer commandBuffer, VkBool32 coverageModulationTableEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(coverageModulationTableEnable)}; host_call(FN(commandBuffer, 600), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetCoverageModulationTableNV(VkCommandBuffer commandBuffer, uint32_t coverageModulationTableCount, const float* pCoverageModulationTable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(coverageModulationTableCount), (uint64_t)(pCoverageModulationTable)}; host_call(FN(commandBuffer, 601), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetShadingRateImageEnableNV(VkCommandBuffer commandBuffer, VkBool32 shadingRateImageEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(shadingRateImageEnable)}; host_call(FN(commandBuffer, 602), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetRepresentativeFragmentTestEnableNV(VkCommandBuffer commandBuffer, VkBool32 representativeFragmentTestEnable) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(representativeFragmentTestEnable)}; host_call(FN(commandBuffer, 603), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetCoverageReductionModeNV(VkCommandBuffer commandBuffer, VkCoverageReductionModeNV coverageReductionMode) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(coverageReductionMode)}; host_call(FN(commandBuffer, 604), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateTensorARM(VkDevice device, const VkTensorCreateInfoARM* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkTensorARM* pTensor) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pTensor)}; return (VkResult)host_call(FN(device, 605), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyTensorARM(VkDevice device, VkTensorARM tensor, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(tensor), 0}; host_call(FN(device, 606), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateTensorViewARM(VkDevice device, const VkTensorViewCreateInfoARM* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkTensorViewARM* pView) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pView)}; return (VkResult)host_call(FN(device, 607), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyTensorViewARM(VkDevice device, VkTensorViewARM tensorView, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(tensorView), 0}; host_call(FN(device, 608), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetTensorMemoryRequirementsARM(VkDevice device, const VkTensorMemoryRequirementsInfoARM* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 609), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBindTensorMemoryARM(VkDevice device, uint32_t bindInfoCount, const VkBindTensorMemoryInfoARM* pBindInfos) { uint64_t a[16] = {real(device), (uint64_t)(bindInfoCount), (uint64_t)(pBindInfos)}; return (VkResult)host_call(FN(device, 610), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceTensorMemoryRequirementsARM(VkDevice device, const VkDeviceTensorMemoryRequirementsARM* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 611), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyTensorARM(VkCommandBuffer commandBuffer, const VkCopyTensorInfoARM* pCopyTensorInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyTensorInfo)}; host_call(FN(commandBuffer, 612), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceExternalTensorPropertiesARM(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceExternalTensorInfoARM* pExternalTensorInfo, VkExternalTensorPropertiesARM* pExternalTensorProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pExternalTensorInfo), (uint64_t)(pExternalTensorProperties)}; host_call(FN(physicalDevice, 613), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetTensorOpaqueCaptureDescriptorDataARM(VkDevice device, const VkTensorCaptureDescriptorDataInfoARM* pInfo, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 614), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetTensorViewOpaqueCaptureDescriptorDataARM(VkDevice device, const VkTensorViewCaptureDescriptorDataInfoARM* pInfo, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 615), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetShaderModuleIdentifierEXT(VkDevice device, VkShaderModule shaderModule, VkShaderModuleIdentifierEXT* pIdentifier) { uint64_t a[16] = {real(device), (uint64_t)(shaderModule), (uint64_t)(pIdentifier)}; host_call(FN(device, 616), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetShaderModuleCreateInfoIdentifierEXT(VkDevice device, const VkShaderModuleCreateInfo* pCreateInfo, VkShaderModuleIdentifierEXT* pIdentifier) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), (uint64_t)(pIdentifier)}; host_call(FN(device, 617), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceOpticalFlowImageFormatsNV(VkPhysicalDevice physicalDevice, const VkOpticalFlowImageFormatInfoNV* pOpticalFlowImageFormatInfo, uint32_t* pFormatCount, VkOpticalFlowImageFormatPropertiesNV* pImageFormatProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pOpticalFlowImageFormatInfo), (uint64_t)(pFormatCount), (uint64_t)(pImageFormatProperties)}; return (VkResult)host_call(FN(physicalDevice, 618), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateOpticalFlowSessionNV(VkDevice device, const VkOpticalFlowSessionCreateInfoNV* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkOpticalFlowSessionNV* pSession) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pSession)}; return (VkResult)host_call(FN(device, 619), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyOpticalFlowSessionNV(VkDevice device, VkOpticalFlowSessionNV session, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(session), 0}; host_call(FN(device, 620), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBindOpticalFlowSessionImageNV(VkDevice device, VkOpticalFlowSessionNV session, VkOpticalFlowSessionBindingPointNV bindingPoint, VkImageView view, VkImageLayout layout) { uint64_t a[16] = {real(device), (uint64_t)(session), (uint64_t)(bindingPoint), (uint64_t)(view), (uint64_t)(layout)}; return (VkResult)host_call(FN(device, 621), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdOpticalFlowExecuteNV(VkCommandBuffer commandBuffer, VkOpticalFlowSessionNV session, const VkOpticalFlowExecuteInfoNV* pExecuteInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(session), (uint64_t)(pExecuteInfo)}; host_call(FN(commandBuffer, 622), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindIndexBuffer2KHR(VkCommandBuffer commandBuffer, VkBuffer buffer, VkDeviceSize offset, VkDeviceSize size, VkIndexType indexType) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(buffer), (uint64_t)(offset), (uint64_t)(size), (uint64_t)(indexType)}; host_call(FN(commandBuffer, 623), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetRenderingAreaGranularityKHR(VkDevice device, const VkRenderingAreaInfo* pRenderingAreaInfo, VkExtent2D* pGranularity) { uint64_t a[16] = {real(device), (uint64_t)(pRenderingAreaInfo), (uint64_t)(pGranularity)}; host_call(FN(device, 624), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceImageSubresourceLayoutKHR(VkDevice device, const VkDeviceImageSubresourceInfo* pInfo, VkSubresourceLayout2* pLayout) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pLayout)}; host_call(FN(device, 625), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetImageSubresourceLayout2KHR(VkDevice device, VkImage image, const VkImageSubresource2* pSubresource, VkSubresourceLayout2* pLayout) { uint64_t a[16] = {real(device), (uint64_t)(image), (uint64_t)(pSubresource), (uint64_t)(pLayout)}; host_call(FN(device, 626), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateShadersEXT(VkDevice device, uint32_t createInfoCount, const VkShaderCreateInfoEXT* pCreateInfos, const VkAllocationCallbacks* pAllocator, VkShaderEXT* pShaders) { uint64_t a[16] = {real(device), (uint64_t)(createInfoCount), (uint64_t)(pCreateInfos), 0, (uint64_t)(pShaders)}; return (VkResult)host_call(FN(device, 627), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyShaderEXT(VkDevice device, VkShaderEXT shader, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(shader), 0}; host_call(FN(device, 628), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetShaderBinaryDataEXT(VkDevice device, VkShaderEXT shader, size_t* pDataSize, void* pData) { uint64_t a[16] = {real(device), (uint64_t)(shader), (uint64_t)(pDataSize), (uint64_t)(pData)}; return (VkResult)host_call(FN(device, 629), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindShadersEXT(VkCommandBuffer commandBuffer, uint32_t stageCount, const VkShaderStageFlagBits* pStages, const VkShaderEXT* pShaders) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(stageCount), (uint64_t)(pStages), (uint64_t)(pShaders)}; host_call(FN(commandBuffer, 630), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDepthClampRangeEXT(VkCommandBuffer commandBuffer, VkDepthClampModeEXT depthClampMode, const VkDepthClampRangeEXT* pDepthClampRange) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(depthClampMode), (uint64_t)(pDepthClampRange)}; host_call(FN(commandBuffer, 631), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreatePipelineBinariesKHR(VkDevice device, const VkPipelineBinaryCreateInfoKHR* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkPipelineBinaryHandlesInfoKHR* pBinaries) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pBinaries)}; return (VkResult)host_call(FN(device, 632), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyPipelineBinaryKHR(VkDevice device, VkPipelineBinaryKHR pipelineBinary, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(pipelineBinary), 0}; host_call(FN(device, 633), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPipelineKeyKHR(VkDevice device, const VkPipelineCreateInfoKHR* pPipelineCreateInfo, VkPipelineBinaryKeyKHR* pPipelineKey) { uint64_t a[16] = {real(device), (uint64_t)(pPipelineCreateInfo), (uint64_t)(pPipelineKey)}; return (VkResult)host_call(FN(device, 634), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPipelineBinaryDataKHR(VkDevice device, const VkPipelineBinaryDataInfoKHR* pInfo, VkPipelineBinaryKeyKHR* pPipelineBinaryKey, size_t* pPipelineBinaryDataSize, void* pPipelineBinaryData) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pPipelineBinaryKey), (uint64_t)(pPipelineBinaryDataSize), (uint64_t)(pPipelineBinaryData)}; return (VkResult)host_call(FN(device, 635), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkReleaseCapturedPipelineDataKHR(VkDevice device, const VkReleaseCapturedPipelineDataInfoKHR* pInfo, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), 0}; return (VkResult)host_call(FN(device, 636), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetFramebufferTilePropertiesQCOM(VkDevice device, VkFramebuffer framebuffer, uint32_t* pPropertiesCount, VkTilePropertiesQCOM* pProperties) { uint64_t a[16] = {real(device), (uint64_t)(framebuffer), (uint64_t)(pPropertiesCount), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(device, 637), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetDynamicRenderingTilePropertiesQCOM(VkDevice device, const VkRenderingInfo* pRenderingInfo, VkTilePropertiesQCOM* pProperties) { uint64_t a[16] = {real(device), (uint64_t)(pRenderingInfo), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(device, 638), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceCooperativeVectorPropertiesNV(VkPhysicalDevice physicalDevice, uint32_t* pPropertyCount, VkCooperativeVectorPropertiesEXT* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pPropertyCount), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(physicalDevice, 639), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkConvertCooperativeVectorMatrixNV(VkDevice device, const VkConvertCooperativeVectorMatrixInfoEXT* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 640), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdConvertCooperativeVectorMatrixNV(VkCommandBuffer commandBuffer, uint32_t infoCount, const VkConvertCooperativeVectorMatrixInfoEXT* pInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(infoCount), (uint64_t)(pInfos)}; host_call(FN(commandBuffer, 641), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceCooperativeMatrixPropertiesKHR(VkPhysicalDevice physicalDevice, uint32_t* pPropertyCount, VkCooperativeMatrixPropertiesKHR* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pPropertyCount), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(physicalDevice, 642), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateDataGraphPipelinesARM(VkDevice device, VkDeferredOperationKHR deferredOperation, VkPipelineCache pipelineCache, uint32_t createInfoCount, const VkDataGraphPipelineCreateInfoARM* pCreateInfos, const VkAllocationCallbacks* pAllocator, VkPipeline* pPipelines) { uint64_t a[16] = {real(device), (uint64_t)(deferredOperation), (uint64_t)(pipelineCache), (uint64_t)(createInfoCount), (uint64_t)(pCreateInfos), 0, (uint64_t)(pPipelines)}; return (VkResult)host_call(FN(device, 643), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateDataGraphPipelineSessionARM(VkDevice device, const VkDataGraphPipelineSessionCreateInfoARM* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkDataGraphPipelineSessionARM* pSession) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pSession)}; return (VkResult)host_call(FN(device, 644), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetDataGraphPipelineSessionBindPointRequirementsARM(VkDevice device, const VkDataGraphPipelineSessionBindPointRequirementsInfoARM* pInfo, uint32_t* pBindPointRequirementCount, VkDataGraphPipelineSessionBindPointRequirementARM* pBindPointRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pBindPointRequirementCount), (uint64_t)(pBindPointRequirements)}; return (VkResult)host_call(FN(device, 645), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDataGraphPipelineSessionMemoryRequirementsARM(VkDevice device, const VkDataGraphPipelineSessionMemoryRequirementsInfoARM* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 646), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkBindDataGraphPipelineSessionMemoryARM(VkDevice device, uint32_t bindInfoCount, const VkBindDataGraphPipelineSessionMemoryInfoARM* pBindInfos) { uint64_t a[16] = {real(device), (uint64_t)(bindInfoCount), (uint64_t)(pBindInfos)}; return (VkResult)host_call(FN(device, 647), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyDataGraphPipelineSessionARM(VkDevice device, VkDataGraphPipelineSessionARM session, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(session), 0}; host_call(FN(device, 648), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDispatchDataGraphARM(VkCommandBuffer commandBuffer, VkDataGraphPipelineSessionARM session, const VkDataGraphPipelineDispatchInfoARM* pInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(session), (uint64_t)(pInfo)}; host_call(FN(commandBuffer, 649), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetDataGraphPipelineAvailablePropertiesARM(VkDevice device, const VkDataGraphPipelineInfoARM* pPipelineInfo, uint32_t* pPropertiesCount, VkDataGraphPipelinePropertyARM* pProperties) { uint64_t a[16] = {real(device), (uint64_t)(pPipelineInfo), (uint64_t)(pPropertiesCount), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(device, 650), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetDataGraphPipelinePropertiesARM(VkDevice device, const VkDataGraphPipelineInfoARM* pPipelineInfo, uint32_t propertiesCount, VkDataGraphPipelinePropertyQueryResultARM* pProperties) { uint64_t a[16] = {real(device), (uint64_t)(pPipelineInfo), (uint64_t)(propertiesCount), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(device, 651), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceQueueFamilyDataGraphPropertiesARM(VkPhysicalDevice physicalDevice, uint32_t queueFamilyIndex, uint32_t* pQueueFamilyDataGraphPropertyCount, VkQueueFamilyDataGraphPropertiesARM* pQueueFamilyDataGraphProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(queueFamilyIndex), (uint64_t)(pQueueFamilyDataGraphPropertyCount), (uint64_t)(pQueueFamilyDataGraphProperties)}; return (VkResult)host_call(FN(physicalDevice, 652), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceQueueFamilyDataGraphProcessingEnginePropertiesARM(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceQueueFamilyDataGraphProcessingEngineInfoARM* pQueueFamilyDataGraphProcessingEngineInfo, VkQueueFamilyDataGraphProcessingEnginePropertiesARM* pQueueFamilyDataGraphProcessingEngineProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pQueueFamilyDataGraphProcessingEngineInfo), (uint64_t)(pQueueFamilyDataGraphProcessingEngineProperties)}; host_call(FN(physicalDevice, 653), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceQueueFamilyDataGraphEngineOperationPropertiesARM(VkPhysicalDevice physicalDevice, uint32_t queueFamilyIndex, const VkQueueFamilyDataGraphPropertiesARM* pQueueFamilyDataGraphProperties, VkBaseOutStructure* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(queueFamilyIndex), (uint64_t)(pQueueFamilyDataGraphProperties), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(physicalDevice, 654), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetAttachmentFeedbackLoopEnableEXT(VkCommandBuffer commandBuffer, VkImageAspectFlags aspectMask) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(aspectMask)}; host_call(FN(commandBuffer, 655), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetLineStippleKHR(VkCommandBuffer commandBuffer, uint32_t lineStippleFactor, uint16_t lineStipplePattern) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(lineStippleFactor), (uint64_t)(lineStipplePattern)}; host_call(FN(commandBuffer, 656), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceCalibrateableTimeDomainsKHR(VkPhysicalDevice physicalDevice, uint32_t* pTimeDomainCount, VkTimeDomainKHR* pTimeDomains) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pTimeDomainCount), (uint64_t)(pTimeDomains)}; return (VkResult)host_call(FN(physicalDevice, 657), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetCalibratedTimestampsKHR(VkDevice device, uint32_t timestampCount, const VkCalibratedTimestampInfoKHR* pTimestampInfos, uint64_t* pTimestamps, uint64_t* pMaxDeviation) { uint64_t a[16] = {real(device), (uint64_t)(timestampCount), (uint64_t)(pTimestampInfos), (uint64_t)(pTimestamps), (uint64_t)(pMaxDeviation)}; return (VkResult)host_call(FN(device, 658), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindDescriptorSets2KHR(VkCommandBuffer commandBuffer, const VkBindDescriptorSetsInfo* pBindDescriptorSetsInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pBindDescriptorSetsInfo)}; host_call(FN(commandBuffer, 659), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushConstants2KHR(VkCommandBuffer commandBuffer, const VkPushConstantsInfo* pPushConstantsInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pPushConstantsInfo)}; host_call(FN(commandBuffer, 660), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushDescriptorSet2KHR(VkCommandBuffer commandBuffer, const VkPushDescriptorSetInfo* pPushDescriptorSetInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pPushDescriptorSetInfo)}; host_call(FN(commandBuffer, 661), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPushDescriptorSetWithTemplate2KHR(VkCommandBuffer commandBuffer, const VkPushDescriptorSetWithTemplateInfo* pPushDescriptorSetWithTemplateInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pPushDescriptorSetWithTemplateInfo)}; host_call(FN(commandBuffer, 662), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetDescriptorBufferOffsets2EXT(VkCommandBuffer commandBuffer, const VkSetDescriptorBufferOffsetsInfoEXT* pSetDescriptorBufferOffsetsInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pSetDescriptorBufferOffsetsInfo)}; host_call(FN(commandBuffer, 663), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindDescriptorBufferEmbeddedSamplers2EXT(VkCommandBuffer commandBuffer, const VkBindDescriptorBufferEmbeddedSamplersInfoEXT* pBindDescriptorBufferEmbeddedSamplersInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pBindDescriptorBufferEmbeddedSamplersInfo)}; host_call(FN(commandBuffer, 664), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBindTileMemoryQCOM(VkCommandBuffer commandBuffer, const VkTileMemoryBindInfoQCOM* pTileMemoryBindInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pTileMemoryBindInfo)}; host_call(FN(commandBuffer, 665), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyMemoryIndirectKHR(VkCommandBuffer commandBuffer, const VkCopyMemoryIndirectInfoKHR* pCopyMemoryIndirectInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyMemoryIndirectInfo)}; host_call(FN(commandBuffer, 666), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdCopyMemoryToImageIndirectKHR(VkCommandBuffer commandBuffer, const VkCopyMemoryToImageIndirectInfoKHR* pCopyMemoryToImageIndirectInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCopyMemoryToImageIndirectInfo)}; host_call(FN(commandBuffer, 667), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDecompressMemoryEXT(VkCommandBuffer commandBuffer, const VkDecompressMemoryInfoEXT* pDecompressMemoryInfoEXT) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pDecompressMemoryInfoEXT)}; host_call(FN(commandBuffer, 668), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdDecompressMemoryIndirectCountEXT(VkCommandBuffer commandBuffer, VkMemoryDecompressionMethodFlagsEXT decompressionMethod, VkDeviceAddress indirectCommandsAddress, VkDeviceAddress indirectCommandsCountAddress, uint32_t maxDecompressionCount, uint32_t stride) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(decompressionMethod), (uint64_t)(indirectCommandsAddress), (uint64_t)(indirectCommandsCountAddress), (uint64_t)(maxDecompressionCount), (uint64_t)(stride)}; host_call(FN(commandBuffer, 669), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetClusterAccelerationStructureBuildSizesNV(VkDevice device, const VkClusterAccelerationStructureInputInfoNV* pInfo, VkAccelerationStructureBuildSizesInfoKHR* pSizeInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pSizeInfo)}; host_call(FN(device, 670), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBuildClusterAccelerationStructureIndirectNV(VkCommandBuffer commandBuffer, const VkClusterAccelerationStructureCommandsInfoNV* pCommandInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pCommandInfos)}; host_call(FN(commandBuffer, 671), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPartitionedAccelerationStructuresBuildSizesNV(VkDevice device, const VkPartitionedAccelerationStructureInstancesInputNV* pInfo, VkAccelerationStructureBuildSizesInfoKHR* pSizeInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pSizeInfo)}; host_call(FN(device, 672), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBuildPartitionedAccelerationStructuresNV(VkCommandBuffer commandBuffer, const VkBuildPartitionedAccelerationStructureInfoNV* pBuildInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pBuildInfo)}; host_call(FN(commandBuffer, 673), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetGeneratedCommandsMemoryRequirementsEXT(VkDevice device, const VkGeneratedCommandsMemoryRequirementsInfoEXT* pInfo, VkMemoryRequirements2* pMemoryRequirements) { uint64_t a[16] = {real(device), (uint64_t)(pInfo), (uint64_t)(pMemoryRequirements)}; host_call(FN(device, 674), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdPreprocessGeneratedCommandsEXT(VkCommandBuffer commandBuffer, const VkGeneratedCommandsInfoEXT* pGeneratedCommandsInfo, VkCommandBuffer stateCommandBuffer) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pGeneratedCommandsInfo), real(stateCommandBuffer)}; host_call(FN(commandBuffer, 675), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdExecuteGeneratedCommandsEXT(VkCommandBuffer commandBuffer, VkBool32 isPreprocessed, const VkGeneratedCommandsInfoEXT* pGeneratedCommandsInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(isPreprocessed), (uint64_t)(pGeneratedCommandsInfo)}; host_call(FN(commandBuffer, 676), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateIndirectCommandsLayoutEXT(VkDevice device, const VkIndirectCommandsLayoutCreateInfoEXT* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkIndirectCommandsLayoutEXT* pIndirectCommandsLayout) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pIndirectCommandsLayout)}; return (VkResult)host_call(FN(device, 677), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyIndirectCommandsLayoutEXT(VkDevice device, VkIndirectCommandsLayoutEXT indirectCommandsLayout, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(indirectCommandsLayout), 0}; host_call(FN(device, 678), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateIndirectExecutionSetEXT(VkDevice device, const VkIndirectExecutionSetCreateInfoEXT* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkIndirectExecutionSetEXT* pIndirectExecutionSet) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pIndirectExecutionSet)}; return (VkResult)host_call(FN(device, 679), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyIndirectExecutionSetEXT(VkDevice device, VkIndirectExecutionSetEXT indirectExecutionSet, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(indirectExecutionSet), 0}; host_call(FN(device, 680), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkUpdateIndirectExecutionSetPipelineEXT(VkDevice device, VkIndirectExecutionSetEXT indirectExecutionSet, uint32_t executionSetWriteCount, const VkWriteIndirectExecutionSetPipelineEXT* pExecutionSetWrites) { uint64_t a[16] = {real(device), (uint64_t)(indirectExecutionSet), (uint64_t)(executionSetWriteCount), (uint64_t)(pExecutionSetWrites)}; host_call(FN(device, 681), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkUpdateIndirectExecutionSetShaderEXT(VkDevice device, VkIndirectExecutionSetEXT indirectExecutionSet, uint32_t executionSetWriteCount, const VkWriteIndirectExecutionSetShaderEXT* pExecutionSetWrites) { uint64_t a[16] = {real(device), (uint64_t)(indirectExecutionSet), (uint64_t)(executionSetWriteCount), (uint64_t)(pExecutionSetWrites)}; host_call(FN(device, 682), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetDeviceFaultReportsKHR(VkDevice device, uint64_t timeout, uint32_t* pFaultCounts, VkDeviceFaultInfoKHR* pFaultInfo) { uint64_t a[16] = {real(device), (uint64_t)(timeout), (uint64_t)(pFaultCounts), (uint64_t)(pFaultInfo)}; return (VkResult)host_call(FN(device, 683), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetDeviceFaultDebugInfoKHR(VkDevice device, VkDeviceFaultDebugInfoKHR* pDebugInfo) { uint64_t a[16] = {real(device), (uint64_t)(pDebugInfo)}; return (VkResult)host_call(FN(device, 684), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceCooperativeMatrixFlexibleDimensionsPropertiesNV(VkPhysicalDevice physicalDevice, uint32_t* pPropertyCount, VkCooperativeMatrixFlexibleDimensionsPropertiesNV* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pPropertyCount), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(physicalDevice, 685), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkEnumeratePhysicalDeviceQueueFamilyPerformanceCountersByRegionARM(VkPhysicalDevice physicalDevice, uint32_t queueFamilyIndex, uint32_t* pCounterCount, VkPerformanceCounterARM* pCounters, VkPerformanceCounterDescriptionARM* pCounterDescriptions) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(queueFamilyIndex), (uint64_t)(pCounterCount), (uint64_t)(pCounters), (uint64_t)(pCounterDescriptions)}; return (VkResult)host_call(FN(physicalDevice, 686), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkEnumeratePhysicalDeviceShaderInstrumentationMetricsARM(VkPhysicalDevice physicalDevice, uint32_t* pDescriptionCount, VkShaderInstrumentationMetricDescriptionARM* pDescriptions) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pDescriptionCount), (uint64_t)(pDescriptions)}; return (VkResult)host_call(FN(physicalDevice, 687), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkCreateShaderInstrumentationARM(VkDevice device, const VkShaderInstrumentationCreateInfoARM* pCreateInfo, const VkAllocationCallbacks* pAllocator, VkShaderInstrumentationARM* pInstrumentation) { uint64_t a[16] = {real(device), (uint64_t)(pCreateInfo), 0, (uint64_t)(pInstrumentation)}; return (VkResult)host_call(FN(device, 688), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkDestroyShaderInstrumentationARM(VkDevice device, VkShaderInstrumentationARM instrumentation, const VkAllocationCallbacks* pAllocator) { uint64_t a[16] = {real(device), (uint64_t)(instrumentation), 0}; host_call(FN(device, 689), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginShaderInstrumentationARM(VkCommandBuffer commandBuffer, VkShaderInstrumentationARM instrumentation) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(instrumentation)}; host_call(FN(commandBuffer, 690), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndShaderInstrumentationARM(VkCommandBuffer commandBuffer) { uint64_t a[16] = {real(commandBuffer)}; host_call(FN(commandBuffer, 691), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetShaderInstrumentationValuesARM(VkDevice device, VkShaderInstrumentationARM instrumentation, uint32_t* pMetricBlockCount, void* pMetricValues, VkShaderInstrumentationValuesFlagsARM flags) { uint64_t a[16] = {real(device), (uint64_t)(instrumentation), (uint64_t)(pMetricBlockCount), (uint64_t)(pMetricValues), (uint64_t)(flags)}; return (VkResult)host_call(FN(device, 692), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkClearShaderInstrumentationMetricsARM(VkDevice device, VkShaderInstrumentationARM instrumentation) { uint64_t a[16] = {real(device), (uint64_t)(instrumentation)}; host_call(FN(device, 693), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndRendering2EXT(VkCommandBuffer commandBuffer, const VkRenderingEndInfoKHR* pRenderingEndInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pRenderingEndInfo)}; host_call(FN(commandBuffer, 694), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdBeginCustomResolveEXT(VkCommandBuffer commandBuffer, const VkBeginCustomResolveInfoEXT* pBeginCustomResolveInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pBeginCustomResolveInfo)}; host_call(FN(commandBuffer, 695), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdEndRendering2KHR(VkCommandBuffer commandBuffer, const VkRenderingEndInfoKHR* pRenderingEndInfo) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pRenderingEndInfo)}; host_call(FN(commandBuffer, 696), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceQueueFamilyDataGraphOpticalFlowImageFormatsARM(VkPhysicalDevice physicalDevice, uint32_t queueFamilyIndex, const VkQueueFamilyDataGraphPropertiesARM* pQueueFamilyDataGraphProperties, const VkDataGraphOpticalFlowImageFormatInfoARM* pOpticalFlowImageFormatInfo, uint32_t* pFormatCount, VkDataGraphOpticalFlowImageFormatPropertiesARM* pImageFormatProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(queueFamilyIndex), (uint64_t)(pQueueFamilyDataGraphProperties), (uint64_t)(pOpticalFlowImageFormatInfo), (uint64_t)(pFormatCount), (uint64_t)(pImageFormatProperties)}; return (VkResult)host_call(FN(physicalDevice, 697), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetComputeOccupancyPriorityNV(VkCommandBuffer commandBuffer, const VkComputeOccupancyPriorityParametersNV* pParameters) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pParameters)}; host_call(FN(commandBuffer, 698), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceCooperativeMatrixProperties2EXT(VkPhysicalDevice physicalDevice, const VkPhysicalDeviceCooperativeMatrixInfo2EXT* pCooperativeMatrixInfo, uint32_t* pPropertyCount, VkCooperativeMatrixProperties2EXT* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pCooperativeMatrixInfo), (uint64_t)(pPropertyCount), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(physicalDevice, 699), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetPhysicalDeviceInternalHandleNV(VkPhysicalDevice physicalDevice, VkInternalHandleNV* pHandle) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pHandle)}; host_call(FN(physicalDevice, 700), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetDeviceInternalHandleNV(VkDevice device, VkInternalHandleNV* pHandle) { uint64_t a[16] = {real(device), (uint64_t)(pHandle)}; host_call(FN(device, 701), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetQueueInternalHandleNV(VkQueue queue, VkInternalHandleNV* pHandle) { uint64_t a[16] = {real(queue), (uint64_t)(pHandle)}; host_call(FN(queue, 702), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkGetCommandBufferInternalHandleNV(VkCommandBuffer commandBuffer, VkInternalHandleNV* pHandle) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(pHandle)}; host_call(FN(commandBuffer, 703), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdSetPrimitiveRestartIndexEXT(VkCommandBuffer commandBuffer, uint32_t primitiveRestartIndex) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(primitiveRestartIndex)}; host_call(FN(commandBuffer, 704), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkGetPhysicalDeviceCooperativeVectorPropertiesEXT(VkPhysicalDevice physicalDevice, uint32_t* pPropertyCount, VkCooperativeVectorPropertiesEXT* pProperties) { uint64_t a[16] = {real(physicalDevice), (uint64_t)(pPropertyCount), (uint64_t)(pProperties)}; return (VkResult)host_call(FN(physicalDevice, 705), a); }
static VKAPI_ATTR VkResult VKAPI_CALL t_vkConvertCooperativeVectorMatrixEXT(VkDevice device, const VkConvertCooperativeVectorMatrixInfoEXT* pInfo) { uint64_t a[16] = {real(device), (uint64_t)(pInfo)}; return (VkResult)host_call(FN(device, 706), a); }
static VKAPI_ATTR void VKAPI_CALL t_vkCmdConvertCooperativeVectorMatrixEXT(VkCommandBuffer commandBuffer, uint32_t infoCount, const VkConvertCooperativeVectorMatrixInfoEXT* pInfos) { uint64_t a[16] = {real(commandBuffer), (uint64_t)(infoCount), (uint64_t)(pInfos)}; host_call(FN(commandBuffer, 707), a); }

#define COMMANDS 708
static const struct command commands[COMMANDS] = {
    {"vkCreateInstance", 0, (PFN_vkVoidFunction)h_vkCreateInstance},
    {"vkDestroyInstance", 1, (PFN_vkVoidFunction)h_vkDestroyInstance},
    {"vkEnumeratePhysicalDevices", 1, (PFN_vkVoidFunction)h_vkEnumeratePhysicalDevices},
    {"vkGetPhysicalDeviceFeatures", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceFeatures},
    {"vkGetPhysicalDeviceFormatProperties", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceFormatProperties},
    {"vkGetPhysicalDeviceImageFormatProperties", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceImageFormatProperties},
    {"vkGetPhysicalDeviceProperties", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceProperties},
    {"vkGetPhysicalDeviceQueueFamilyProperties", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceQueueFamilyProperties},
    {"vkGetPhysicalDeviceMemoryProperties", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceMemoryProperties},
    {"vkGetInstanceProcAddr", 0, (PFN_vkVoidFunction)h_vkGetInstanceProcAddr},
    {"vkGetDeviceProcAddr", 2, (PFN_vkVoidFunction)h_vkGetDeviceProcAddr},
    {"vkCreateDevice", 1, (PFN_vkVoidFunction)h_vkCreateDevice},
    {"vkDestroyDevice", 2, (PFN_vkVoidFunction)h_vkDestroyDevice},
    {"vkEnumerateInstanceExtensionProperties", 0, (PFN_vkVoidFunction)h_vkEnumerateInstanceExtensionProperties},
    {"vkEnumerateDeviceExtensionProperties", 1, (PFN_vkVoidFunction)h_vkEnumerateDeviceExtensionProperties},
    {"vkEnumerateInstanceLayerProperties", 0, (PFN_vkVoidFunction)h_vkEnumerateInstanceLayerProperties},
    {"vkEnumerateDeviceLayerProperties", 1, (PFN_vkVoidFunction)h_vkEnumerateDeviceLayerProperties},
    {"vkGetDeviceQueue", 2, (PFN_vkVoidFunction)h_vkGetDeviceQueue},
    {"vkQueueSubmit", 2, (PFN_vkVoidFunction)h_vkQueueSubmit},
    {"vkQueueWaitIdle", 2, (PFN_vkVoidFunction)h_vkQueueWaitIdle},
    {"vkDeviceWaitIdle", 2, (PFN_vkVoidFunction)t_vkDeviceWaitIdle},
    {"vkAllocateMemory", 2, (PFN_vkVoidFunction)t_vkAllocateMemory},
    {"vkFreeMemory", 2, (PFN_vkVoidFunction)t_vkFreeMemory},
    {"vkMapMemory", 2, (PFN_vkVoidFunction)t_vkMapMemory},
    {"vkUnmapMemory", 2, (PFN_vkVoidFunction)t_vkUnmapMemory},
    {"vkFlushMappedMemoryRanges", 2, (PFN_vkVoidFunction)t_vkFlushMappedMemoryRanges},
    {"vkInvalidateMappedMemoryRanges", 2, (PFN_vkVoidFunction)t_vkInvalidateMappedMemoryRanges},
    {"vkGetDeviceMemoryCommitment", 2, (PFN_vkVoidFunction)t_vkGetDeviceMemoryCommitment},
    {"vkBindBufferMemory", 2, (PFN_vkVoidFunction)t_vkBindBufferMemory},
    {"vkBindImageMemory", 2, (PFN_vkVoidFunction)t_vkBindImageMemory},
    {"vkGetBufferMemoryRequirements", 2, (PFN_vkVoidFunction)t_vkGetBufferMemoryRequirements},
    {"vkGetImageMemoryRequirements", 2, (PFN_vkVoidFunction)t_vkGetImageMemoryRequirements},
    {"vkGetImageSparseMemoryRequirements", 2, (PFN_vkVoidFunction)t_vkGetImageSparseMemoryRequirements},
    {"vkGetPhysicalDeviceSparseImageFormatProperties", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceSparseImageFormatProperties},
    {"vkQueueBindSparse", 2, (PFN_vkVoidFunction)h_vkQueueBindSparse},
    {"vkCreateFence", 2, (PFN_vkVoidFunction)t_vkCreateFence},
    {"vkDestroyFence", 2, (PFN_vkVoidFunction)t_vkDestroyFence},
    {"vkResetFences", 2, (PFN_vkVoidFunction)t_vkResetFences},
    {"vkGetFenceStatus", 2, (PFN_vkVoidFunction)t_vkGetFenceStatus},
    {"vkWaitForFences", 2, (PFN_vkVoidFunction)t_vkWaitForFences},
    {"vkCreateSemaphore", 2, (PFN_vkVoidFunction)t_vkCreateSemaphore},
    {"vkDestroySemaphore", 2, (PFN_vkVoidFunction)t_vkDestroySemaphore},
    {"vkCreateQueryPool", 2, (PFN_vkVoidFunction)t_vkCreateQueryPool},
    {"vkDestroyQueryPool", 2, (PFN_vkVoidFunction)t_vkDestroyQueryPool},
    {"vkGetQueryPoolResults", 2, (PFN_vkVoidFunction)t_vkGetQueryPoolResults},
    {"vkCreateBuffer", 2, (PFN_vkVoidFunction)t_vkCreateBuffer},
    {"vkDestroyBuffer", 2, (PFN_vkVoidFunction)t_vkDestroyBuffer},
    {"vkCreateImage", 2, (PFN_vkVoidFunction)t_vkCreateImage},
    {"vkDestroyImage", 2, (PFN_vkVoidFunction)t_vkDestroyImage},
    {"vkGetImageSubresourceLayout", 2, (PFN_vkVoidFunction)t_vkGetImageSubresourceLayout},
    {"vkCreateImageView", 2, (PFN_vkVoidFunction)t_vkCreateImageView},
    {"vkDestroyImageView", 2, (PFN_vkVoidFunction)t_vkDestroyImageView},
    {"vkCreateCommandPool", 2, (PFN_vkVoidFunction)t_vkCreateCommandPool},
    {"vkDestroyCommandPool", 2, (PFN_vkVoidFunction)h_vkDestroyCommandPool},
    {"vkResetCommandPool", 2, (PFN_vkVoidFunction)t_vkResetCommandPool},
    {"vkAllocateCommandBuffers", 2, (PFN_vkVoidFunction)h_vkAllocateCommandBuffers},
    {"vkFreeCommandBuffers", 2, (PFN_vkVoidFunction)h_vkFreeCommandBuffers},
    {"vkBeginCommandBuffer", 2, (PFN_vkVoidFunction)t_vkBeginCommandBuffer},
    {"vkEndCommandBuffer", 2, (PFN_vkVoidFunction)t_vkEndCommandBuffer},
    {"vkResetCommandBuffer", 2, (PFN_vkVoidFunction)t_vkResetCommandBuffer},
    {"vkCmdCopyBuffer", 2, (PFN_vkVoidFunction)t_vkCmdCopyBuffer},
    {"vkCmdCopyImage", 2, (PFN_vkVoidFunction)t_vkCmdCopyImage},
    {"vkCmdCopyBufferToImage", 2, (PFN_vkVoidFunction)t_vkCmdCopyBufferToImage},
    {"vkCmdCopyImageToBuffer", 2, (PFN_vkVoidFunction)t_vkCmdCopyImageToBuffer},
    {"vkCmdUpdateBuffer", 2, (PFN_vkVoidFunction)t_vkCmdUpdateBuffer},
    {"vkCmdFillBuffer", 2, (PFN_vkVoidFunction)t_vkCmdFillBuffer},
    {"vkCmdPipelineBarrier", 2, (PFN_vkVoidFunction)t_vkCmdPipelineBarrier},
    {"vkCmdBeginQuery", 2, (PFN_vkVoidFunction)t_vkCmdBeginQuery},
    {"vkCmdEndQuery", 2, (PFN_vkVoidFunction)t_vkCmdEndQuery},
    {"vkCmdResetQueryPool", 2, (PFN_vkVoidFunction)t_vkCmdResetQueryPool},
    {"vkCmdWriteTimestamp", 2, (PFN_vkVoidFunction)t_vkCmdWriteTimestamp},
    {"vkCmdCopyQueryPoolResults", 2, (PFN_vkVoidFunction)t_vkCmdCopyQueryPoolResults},
    {"vkCmdExecuteCommands", 2, (PFN_vkVoidFunction)h_vkCmdExecuteCommands},
    {"vkCreateEvent", 2, (PFN_vkVoidFunction)t_vkCreateEvent},
    {"vkDestroyEvent", 2, (PFN_vkVoidFunction)t_vkDestroyEvent},
    {"vkGetEventStatus", 2, (PFN_vkVoidFunction)t_vkGetEventStatus},
    {"vkSetEvent", 2, (PFN_vkVoidFunction)t_vkSetEvent},
    {"vkResetEvent", 2, (PFN_vkVoidFunction)t_vkResetEvent},
    {"vkCreateBufferView", 2, (PFN_vkVoidFunction)t_vkCreateBufferView},
    {"vkDestroyBufferView", 2, (PFN_vkVoidFunction)t_vkDestroyBufferView},
    {"vkCreateShaderModule", 2, (PFN_vkVoidFunction)t_vkCreateShaderModule},
    {"vkDestroyShaderModule", 2, (PFN_vkVoidFunction)t_vkDestroyShaderModule},
    {"vkCreatePipelineCache", 2, (PFN_vkVoidFunction)t_vkCreatePipelineCache},
    {"vkDestroyPipelineCache", 2, (PFN_vkVoidFunction)t_vkDestroyPipelineCache},
    {"vkGetPipelineCacheData", 2, (PFN_vkVoidFunction)t_vkGetPipelineCacheData},
    {"vkMergePipelineCaches", 2, (PFN_vkVoidFunction)t_vkMergePipelineCaches},
    {"vkCreateComputePipelines", 2, (PFN_vkVoidFunction)t_vkCreateComputePipelines},
    {"vkDestroyPipeline", 2, (PFN_vkVoidFunction)t_vkDestroyPipeline},
    {"vkCreatePipelineLayout", 2, (PFN_vkVoidFunction)t_vkCreatePipelineLayout},
    {"vkDestroyPipelineLayout", 2, (PFN_vkVoidFunction)t_vkDestroyPipelineLayout},
    {"vkCreateSampler", 2, (PFN_vkVoidFunction)t_vkCreateSampler},
    {"vkDestroySampler", 2, (PFN_vkVoidFunction)t_vkDestroySampler},
    {"vkCreateDescriptorSetLayout", 2, (PFN_vkVoidFunction)t_vkCreateDescriptorSetLayout},
    {"vkDestroyDescriptorSetLayout", 2, (PFN_vkVoidFunction)t_vkDestroyDescriptorSetLayout},
    {"vkCreateDescriptorPool", 2, (PFN_vkVoidFunction)t_vkCreateDescriptorPool},
    {"vkDestroyDescriptorPool", 2, (PFN_vkVoidFunction)t_vkDestroyDescriptorPool},
    {"vkResetDescriptorPool", 2, (PFN_vkVoidFunction)t_vkResetDescriptorPool},
    {"vkAllocateDescriptorSets", 2, (PFN_vkVoidFunction)t_vkAllocateDescriptorSets},
    {"vkFreeDescriptorSets", 2, (PFN_vkVoidFunction)t_vkFreeDescriptorSets},
    {"vkUpdateDescriptorSets", 2, (PFN_vkVoidFunction)t_vkUpdateDescriptorSets},
    {"vkCmdBindPipeline", 2, (PFN_vkVoidFunction)t_vkCmdBindPipeline},
    {"vkCmdBindDescriptorSets", 2, (PFN_vkVoidFunction)t_vkCmdBindDescriptorSets},
    {"vkCmdClearColorImage", 2, (PFN_vkVoidFunction)t_vkCmdClearColorImage},
    {"vkCmdDispatch", 2, (PFN_vkVoidFunction)t_vkCmdDispatch},
    {"vkCmdDispatchIndirect", 2, (PFN_vkVoidFunction)t_vkCmdDispatchIndirect},
    {"vkCmdSetEvent", 2, (PFN_vkVoidFunction)t_vkCmdSetEvent},
    {"vkCmdResetEvent", 2, (PFN_vkVoidFunction)t_vkCmdResetEvent},
    {"vkCmdWaitEvents", 2, (PFN_vkVoidFunction)t_vkCmdWaitEvents},
    {"vkCmdPushConstants", 2, (PFN_vkVoidFunction)t_vkCmdPushConstants},
    {"vkCreateGraphicsPipelines", 2, (PFN_vkVoidFunction)t_vkCreateGraphicsPipelines},
    {"vkCreateFramebuffer", 2, (PFN_vkVoidFunction)t_vkCreateFramebuffer},
    {"vkDestroyFramebuffer", 2, (PFN_vkVoidFunction)t_vkDestroyFramebuffer},
    {"vkCreateRenderPass", 2, (PFN_vkVoidFunction)t_vkCreateRenderPass},
    {"vkDestroyRenderPass", 2, (PFN_vkVoidFunction)t_vkDestroyRenderPass},
    {"vkGetRenderAreaGranularity", 2, (PFN_vkVoidFunction)t_vkGetRenderAreaGranularity},
    {"vkCmdSetViewport", 2, (PFN_vkVoidFunction)t_vkCmdSetViewport},
    {"vkCmdSetScissor", 2, (PFN_vkVoidFunction)t_vkCmdSetScissor},
    {"vkCmdSetLineWidth", 2, (PFN_vkVoidFunction)t_vkCmdSetLineWidth},
    {"vkCmdSetDepthBias", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthBias},
    {"vkCmdSetBlendConstants", 2, (PFN_vkVoidFunction)t_vkCmdSetBlendConstants},
    {"vkCmdSetDepthBounds", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthBounds},
    {"vkCmdSetStencilCompareMask", 2, (PFN_vkVoidFunction)t_vkCmdSetStencilCompareMask},
    {"vkCmdSetStencilWriteMask", 2, (PFN_vkVoidFunction)t_vkCmdSetStencilWriteMask},
    {"vkCmdSetStencilReference", 2, (PFN_vkVoidFunction)t_vkCmdSetStencilReference},
    {"vkCmdBindIndexBuffer", 2, (PFN_vkVoidFunction)t_vkCmdBindIndexBuffer},
    {"vkCmdBindVertexBuffers", 2, (PFN_vkVoidFunction)t_vkCmdBindVertexBuffers},
    {"vkCmdDraw", 2, (PFN_vkVoidFunction)t_vkCmdDraw},
    {"vkCmdDrawIndexed", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndexed},
    {"vkCmdDrawIndirect", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndirect},
    {"vkCmdDrawIndexedIndirect", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndexedIndirect},
    {"vkCmdBlitImage", 2, (PFN_vkVoidFunction)t_vkCmdBlitImage},
    {"vkCmdClearDepthStencilImage", 2, (PFN_vkVoidFunction)t_vkCmdClearDepthStencilImage},
    {"vkCmdClearAttachments", 2, (PFN_vkVoidFunction)t_vkCmdClearAttachments},
    {"vkCmdResolveImage", 2, (PFN_vkVoidFunction)t_vkCmdResolveImage},
    {"vkCmdBeginRenderPass", 2, (PFN_vkVoidFunction)t_vkCmdBeginRenderPass},
    {"vkCmdNextSubpass", 2, (PFN_vkVoidFunction)t_vkCmdNextSubpass},
    {"vkCmdEndRenderPass", 2, (PFN_vkVoidFunction)t_vkCmdEndRenderPass},
    {"vkEnumerateInstanceVersion", 0, (PFN_vkVoidFunction)t_vkEnumerateInstanceVersion},
    {"vkBindBufferMemory2", 2, (PFN_vkVoidFunction)t_vkBindBufferMemory2},
    {"vkBindImageMemory2", 2, (PFN_vkVoidFunction)t_vkBindImageMemory2},
    {"vkGetDeviceGroupPeerMemoryFeatures", 2, (PFN_vkVoidFunction)t_vkGetDeviceGroupPeerMemoryFeatures},
    {"vkCmdSetDeviceMask", 2, (PFN_vkVoidFunction)t_vkCmdSetDeviceMask},
    {"vkEnumeratePhysicalDeviceGroups", 1, (PFN_vkVoidFunction)h_vkEnumeratePhysicalDeviceGroups},
    {"vkGetImageMemoryRequirements2", 2, (PFN_vkVoidFunction)t_vkGetImageMemoryRequirements2},
    {"vkGetBufferMemoryRequirements2", 2, (PFN_vkVoidFunction)t_vkGetBufferMemoryRequirements2},
    {"vkGetImageSparseMemoryRequirements2", 2, (PFN_vkVoidFunction)t_vkGetImageSparseMemoryRequirements2},
    {"vkGetPhysicalDeviceFeatures2", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceFeatures2},
    {"vkGetPhysicalDeviceProperties2", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceProperties2},
    {"vkGetPhysicalDeviceFormatProperties2", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceFormatProperties2},
    {"vkGetPhysicalDeviceImageFormatProperties2", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceImageFormatProperties2},
    {"vkGetPhysicalDeviceQueueFamilyProperties2", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceQueueFamilyProperties2},
    {"vkGetPhysicalDeviceMemoryProperties2", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceMemoryProperties2},
    {"vkGetPhysicalDeviceSparseImageFormatProperties2", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceSparseImageFormatProperties2},
    {"vkTrimCommandPool", 2, (PFN_vkVoidFunction)t_vkTrimCommandPool},
    {"vkGetDeviceQueue2", 2, (PFN_vkVoidFunction)h_vkGetDeviceQueue2},
    {"vkGetPhysicalDeviceExternalBufferProperties", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceExternalBufferProperties},
    {"vkGetPhysicalDeviceExternalFenceProperties", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceExternalFenceProperties},
    {"vkGetPhysicalDeviceExternalSemaphoreProperties", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceExternalSemaphoreProperties},
    {"vkCmdDispatchBase", 2, (PFN_vkVoidFunction)t_vkCmdDispatchBase},
    {"vkCreateDescriptorUpdateTemplate", 2, (PFN_vkVoidFunction)t_vkCreateDescriptorUpdateTemplate},
    {"vkDestroyDescriptorUpdateTemplate", 2, (PFN_vkVoidFunction)t_vkDestroyDescriptorUpdateTemplate},
    {"vkUpdateDescriptorSetWithTemplate", 2, (PFN_vkVoidFunction)t_vkUpdateDescriptorSetWithTemplate},
    {"vkGetDescriptorSetLayoutSupport", 2, (PFN_vkVoidFunction)t_vkGetDescriptorSetLayoutSupport},
    {"vkCreateSamplerYcbcrConversion", 2, (PFN_vkVoidFunction)t_vkCreateSamplerYcbcrConversion},
    {"vkDestroySamplerYcbcrConversion", 2, (PFN_vkVoidFunction)t_vkDestroySamplerYcbcrConversion},
    {"vkResetQueryPool", 2, (PFN_vkVoidFunction)t_vkResetQueryPool},
    {"vkGetSemaphoreCounterValue", 2, (PFN_vkVoidFunction)t_vkGetSemaphoreCounterValue},
    {"vkWaitSemaphores", 2, (PFN_vkVoidFunction)t_vkWaitSemaphores},
    {"vkSignalSemaphore", 2, (PFN_vkVoidFunction)t_vkSignalSemaphore},
    {"vkGetBufferDeviceAddress", 2, (PFN_vkVoidFunction)t_vkGetBufferDeviceAddress},
    {"vkGetBufferOpaqueCaptureAddress", 2, (PFN_vkVoidFunction)t_vkGetBufferOpaqueCaptureAddress},
    {"vkGetDeviceMemoryOpaqueCaptureAddress", 2, (PFN_vkVoidFunction)t_vkGetDeviceMemoryOpaqueCaptureAddress},
    {"vkCmdDrawIndirectCount", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndirectCount},
    {"vkCmdDrawIndexedIndirectCount", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndexedIndirectCount},
    {"vkCreateRenderPass2", 2, (PFN_vkVoidFunction)t_vkCreateRenderPass2},
    {"vkCmdBeginRenderPass2", 2, (PFN_vkVoidFunction)t_vkCmdBeginRenderPass2},
    {"vkCmdNextSubpass2", 2, (PFN_vkVoidFunction)t_vkCmdNextSubpass2},
    {"vkCmdEndRenderPass2", 2, (PFN_vkVoidFunction)t_vkCmdEndRenderPass2},
    {"vkGetPhysicalDeviceToolProperties", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceToolProperties},
    {"vkCreatePrivateDataSlot", 2, (PFN_vkVoidFunction)t_vkCreatePrivateDataSlot},
    {"vkDestroyPrivateDataSlot", 2, (PFN_vkVoidFunction)t_vkDestroyPrivateDataSlot},
    {"vkSetPrivateData", 2, (PFN_vkVoidFunction)t_vkSetPrivateData},
    {"vkGetPrivateData", 2, (PFN_vkVoidFunction)t_vkGetPrivateData},
    {"vkCmdPipelineBarrier2", 2, (PFN_vkVoidFunction)t_vkCmdPipelineBarrier2},
    {"vkCmdWriteTimestamp2", 2, (PFN_vkVoidFunction)t_vkCmdWriteTimestamp2},
    {"vkQueueSubmit2", 2, (PFN_vkVoidFunction)h_vkQueueSubmit2},
    {"vkCmdCopyBuffer2", 2, (PFN_vkVoidFunction)t_vkCmdCopyBuffer2},
    {"vkCmdCopyImage2", 2, (PFN_vkVoidFunction)t_vkCmdCopyImage2},
    {"vkCmdCopyBufferToImage2", 2, (PFN_vkVoidFunction)t_vkCmdCopyBufferToImage2},
    {"vkCmdCopyImageToBuffer2", 2, (PFN_vkVoidFunction)t_vkCmdCopyImageToBuffer2},
    {"vkGetDeviceBufferMemoryRequirements", 2, (PFN_vkVoidFunction)t_vkGetDeviceBufferMemoryRequirements},
    {"vkGetDeviceImageMemoryRequirements", 2, (PFN_vkVoidFunction)t_vkGetDeviceImageMemoryRequirements},
    {"vkGetDeviceImageSparseMemoryRequirements", 2, (PFN_vkVoidFunction)t_vkGetDeviceImageSparseMemoryRequirements},
    {"vkCmdSetEvent2", 2, (PFN_vkVoidFunction)t_vkCmdSetEvent2},
    {"vkCmdResetEvent2", 2, (PFN_vkVoidFunction)t_vkCmdResetEvent2},
    {"vkCmdWaitEvents2", 2, (PFN_vkVoidFunction)t_vkCmdWaitEvents2},
    {"vkCmdBlitImage2", 2, (PFN_vkVoidFunction)t_vkCmdBlitImage2},
    {"vkCmdResolveImage2", 2, (PFN_vkVoidFunction)t_vkCmdResolveImage2},
    {"vkCmdBeginRendering", 2, (PFN_vkVoidFunction)t_vkCmdBeginRendering},
    {"vkCmdEndRendering", 2, (PFN_vkVoidFunction)t_vkCmdEndRendering},
    {"vkCmdSetCullMode", 2, (PFN_vkVoidFunction)t_vkCmdSetCullMode},
    {"vkCmdSetFrontFace", 2, (PFN_vkVoidFunction)t_vkCmdSetFrontFace},
    {"vkCmdSetPrimitiveTopology", 2, (PFN_vkVoidFunction)t_vkCmdSetPrimitiveTopology},
    {"vkCmdSetViewportWithCount", 2, (PFN_vkVoidFunction)t_vkCmdSetViewportWithCount},
    {"vkCmdSetScissorWithCount", 2, (PFN_vkVoidFunction)t_vkCmdSetScissorWithCount},
    {"vkCmdBindVertexBuffers2", 2, (PFN_vkVoidFunction)t_vkCmdBindVertexBuffers2},
    {"vkCmdSetDepthTestEnable", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthTestEnable},
    {"vkCmdSetDepthWriteEnable", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthWriteEnable},
    {"vkCmdSetDepthCompareOp", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthCompareOp},
    {"vkCmdSetDepthBoundsTestEnable", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthBoundsTestEnable},
    {"vkCmdSetStencilTestEnable", 2, (PFN_vkVoidFunction)t_vkCmdSetStencilTestEnable},
    {"vkCmdSetStencilOp", 2, (PFN_vkVoidFunction)t_vkCmdSetStencilOp},
    {"vkCmdSetRasterizerDiscardEnable", 2, (PFN_vkVoidFunction)t_vkCmdSetRasterizerDiscardEnable},
    {"vkCmdSetDepthBiasEnable", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthBiasEnable},
    {"vkCmdSetPrimitiveRestartEnable", 2, (PFN_vkVoidFunction)t_vkCmdSetPrimitiveRestartEnable},
    {"vkMapMemory2", 2, (PFN_vkVoidFunction)t_vkMapMemory2},
    {"vkUnmapMemory2", 2, (PFN_vkVoidFunction)t_vkUnmapMemory2},
    {"vkGetDeviceImageSubresourceLayout", 2, (PFN_vkVoidFunction)t_vkGetDeviceImageSubresourceLayout},
    {"vkGetImageSubresourceLayout2", 2, (PFN_vkVoidFunction)t_vkGetImageSubresourceLayout2},
    {"vkCopyMemoryToImage", 2, (PFN_vkVoidFunction)t_vkCopyMemoryToImage},
    {"vkCopyImageToMemory", 2, (PFN_vkVoidFunction)t_vkCopyImageToMemory},
    {"vkCopyImageToImage", 2, (PFN_vkVoidFunction)t_vkCopyImageToImage},
    {"vkTransitionImageLayout", 2, (PFN_vkVoidFunction)t_vkTransitionImageLayout},
    {"vkCmdPushDescriptorSet", 2, (PFN_vkVoidFunction)t_vkCmdPushDescriptorSet},
    {"vkCmdPushDescriptorSetWithTemplate", 2, (PFN_vkVoidFunction)t_vkCmdPushDescriptorSetWithTemplate},
    {"vkCmdBindDescriptorSets2", 2, (PFN_vkVoidFunction)t_vkCmdBindDescriptorSets2},
    {"vkCmdPushConstants2", 2, (PFN_vkVoidFunction)t_vkCmdPushConstants2},
    {"vkCmdPushDescriptorSet2", 2, (PFN_vkVoidFunction)t_vkCmdPushDescriptorSet2},
    {"vkCmdPushDescriptorSetWithTemplate2", 2, (PFN_vkVoidFunction)t_vkCmdPushDescriptorSetWithTemplate2},
    {"vkCmdSetLineStipple", 2, (PFN_vkVoidFunction)t_vkCmdSetLineStipple},
    {"vkCmdBindIndexBuffer2", 2, (PFN_vkVoidFunction)t_vkCmdBindIndexBuffer2},
    {"vkGetRenderingAreaGranularity", 2, (PFN_vkVoidFunction)t_vkGetRenderingAreaGranularity},
    {"vkCmdSetRenderingAttachmentLocations", 2, (PFN_vkVoidFunction)t_vkCmdSetRenderingAttachmentLocations},
    {"vkCmdSetRenderingInputAttachmentIndices", 2, (PFN_vkVoidFunction)t_vkCmdSetRenderingInputAttachmentIndices},
    {"vkDebugMarkerSetObjectTagEXT", 2, (PFN_vkVoidFunction)t_vkDebugMarkerSetObjectTagEXT},
    {"vkDebugMarkerSetObjectNameEXT", 2, (PFN_vkVoidFunction)t_vkDebugMarkerSetObjectNameEXT},
    {"vkCmdDebugMarkerBeginEXT", 2, (PFN_vkVoidFunction)t_vkCmdDebugMarkerBeginEXT},
    {"vkCmdDebugMarkerEndEXT", 2, (PFN_vkVoidFunction)t_vkCmdDebugMarkerEndEXT},
    {"vkCmdDebugMarkerInsertEXT", 2, (PFN_vkVoidFunction)t_vkCmdDebugMarkerInsertEXT},
    {"vkGetPhysicalDeviceVideoCapabilitiesKHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceVideoCapabilitiesKHR},
    {"vkGetPhysicalDeviceVideoFormatPropertiesKHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceVideoFormatPropertiesKHR},
    {"vkCreateVideoSessionKHR", 2, (PFN_vkVoidFunction)t_vkCreateVideoSessionKHR},
    {"vkDestroyVideoSessionKHR", 2, (PFN_vkVoidFunction)t_vkDestroyVideoSessionKHR},
    {"vkGetVideoSessionMemoryRequirementsKHR", 2, (PFN_vkVoidFunction)t_vkGetVideoSessionMemoryRequirementsKHR},
    {"vkBindVideoSessionMemoryKHR", 2, (PFN_vkVoidFunction)t_vkBindVideoSessionMemoryKHR},
    {"vkCreateVideoSessionParametersKHR", 2, (PFN_vkVoidFunction)t_vkCreateVideoSessionParametersKHR},
    {"vkUpdateVideoSessionParametersKHR", 2, (PFN_vkVoidFunction)t_vkUpdateVideoSessionParametersKHR},
    {"vkDestroyVideoSessionParametersKHR", 2, (PFN_vkVoidFunction)t_vkDestroyVideoSessionParametersKHR},
    {"vkCmdBeginVideoCodingKHR", 2, (PFN_vkVoidFunction)t_vkCmdBeginVideoCodingKHR},
    {"vkCmdEndVideoCodingKHR", 2, (PFN_vkVoidFunction)t_vkCmdEndVideoCodingKHR},
    {"vkCmdControlVideoCodingKHR", 2, (PFN_vkVoidFunction)t_vkCmdControlVideoCodingKHR},
    {"vkCmdDecodeVideoKHR", 2, (PFN_vkVoidFunction)t_vkCmdDecodeVideoKHR},
    {"vkCmdBindTransformFeedbackBuffersEXT", 2, (PFN_vkVoidFunction)t_vkCmdBindTransformFeedbackBuffersEXT},
    {"vkCmdBeginTransformFeedbackEXT", 2, (PFN_vkVoidFunction)t_vkCmdBeginTransformFeedbackEXT},
    {"vkCmdEndTransformFeedbackEXT", 2, (PFN_vkVoidFunction)t_vkCmdEndTransformFeedbackEXT},
    {"vkCmdBeginQueryIndexedEXT", 2, (PFN_vkVoidFunction)t_vkCmdBeginQueryIndexedEXT},
    {"vkCmdEndQueryIndexedEXT", 2, (PFN_vkVoidFunction)t_vkCmdEndQueryIndexedEXT},
    {"vkCmdDrawIndirectByteCountEXT", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndirectByteCountEXT},
    {"vkCreateCuModuleNVX", 2, (PFN_vkVoidFunction)t_vkCreateCuModuleNVX},
    {"vkCreateCuFunctionNVX", 2, (PFN_vkVoidFunction)t_vkCreateCuFunctionNVX},
    {"vkDestroyCuModuleNVX", 2, (PFN_vkVoidFunction)t_vkDestroyCuModuleNVX},
    {"vkDestroyCuFunctionNVX", 2, (PFN_vkVoidFunction)t_vkDestroyCuFunctionNVX},
    {"vkCmdCuLaunchKernelNVX", 2, (PFN_vkVoidFunction)t_vkCmdCuLaunchKernelNVX},
    {"vkGetImageViewHandleNVX", 2, (PFN_vkVoidFunction)t_vkGetImageViewHandleNVX},
    {"vkGetImageViewHandle64NVX", 2, (PFN_vkVoidFunction)t_vkGetImageViewHandle64NVX},
    {"vkGetImageViewAddressNVX", 2, (PFN_vkVoidFunction)t_vkGetImageViewAddressNVX},
    {"vkGetDeviceCombinedImageSamplerIndexNVX", 2, (PFN_vkVoidFunction)t_vkGetDeviceCombinedImageSamplerIndexNVX},
    {"vkCmdDrawIndirectCountAMD", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndirectCountAMD},
    {"vkCmdDrawIndexedIndirectCountAMD", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndexedIndirectCountAMD},
    {"vkGetShaderInfoAMD", 2, (PFN_vkVoidFunction)t_vkGetShaderInfoAMD},
    {"vkCmdBeginRenderingKHR", 2, (PFN_vkVoidFunction)t_vkCmdBeginRenderingKHR},
    {"vkCmdEndRenderingKHR", 2, (PFN_vkVoidFunction)t_vkCmdEndRenderingKHR},
    {"vkGetPhysicalDeviceExternalImageFormatPropertiesNV", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceExternalImageFormatPropertiesNV},
    {"vkGetPhysicalDeviceFeatures2KHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceFeatures2KHR},
    {"vkGetPhysicalDeviceProperties2KHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceProperties2KHR},
    {"vkGetPhysicalDeviceFormatProperties2KHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceFormatProperties2KHR},
    {"vkGetPhysicalDeviceImageFormatProperties2KHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceImageFormatProperties2KHR},
    {"vkGetPhysicalDeviceQueueFamilyProperties2KHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceQueueFamilyProperties2KHR},
    {"vkGetPhysicalDeviceMemoryProperties2KHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceMemoryProperties2KHR},
    {"vkGetPhysicalDeviceSparseImageFormatProperties2KHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceSparseImageFormatProperties2KHR},
    {"vkGetDeviceGroupPeerMemoryFeaturesKHR", 2, (PFN_vkVoidFunction)t_vkGetDeviceGroupPeerMemoryFeaturesKHR},
    {"vkCmdSetDeviceMaskKHR", 2, (PFN_vkVoidFunction)t_vkCmdSetDeviceMaskKHR},
    {"vkCmdDispatchBaseKHR", 2, (PFN_vkVoidFunction)t_vkCmdDispatchBaseKHR},
    {"vkGetDeviceGroupPresentCapabilitiesKHR", 2, (PFN_vkVoidFunction)t_vkGetDeviceGroupPresentCapabilitiesKHR},
    {"vkGetDeviceGroupSurfacePresentModesKHR", 2, (PFN_vkVoidFunction)t_vkGetDeviceGroupSurfacePresentModesKHR},
    {"vkGetPhysicalDevicePresentRectanglesKHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDevicePresentRectanglesKHR},
    {"vkAcquireNextImage2KHR", 2, (PFN_vkVoidFunction)t_vkAcquireNextImage2KHR},
    {"vkTrimCommandPoolKHR", 2, (PFN_vkVoidFunction)t_vkTrimCommandPoolKHR},
    {"vkEnumeratePhysicalDeviceGroupsKHR", 1, (PFN_vkVoidFunction)h_vkEnumeratePhysicalDeviceGroups},
    {"vkGetPhysicalDeviceExternalBufferPropertiesKHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceExternalBufferPropertiesKHR},
    {"vkGetMemoryFdKHR", 2, (PFN_vkVoidFunction)t_vkGetMemoryFdKHR},
    {"vkGetMemoryFdPropertiesKHR", 2, (PFN_vkVoidFunction)t_vkGetMemoryFdPropertiesKHR},
    {"vkGetPhysicalDeviceExternalSemaphorePropertiesKHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceExternalSemaphorePropertiesKHR},
    {"vkImportSemaphoreFdKHR", 2, (PFN_vkVoidFunction)t_vkImportSemaphoreFdKHR},
    {"vkGetSemaphoreFdKHR", 2, (PFN_vkVoidFunction)t_vkGetSemaphoreFdKHR},
    {"vkCmdPushDescriptorSetKHR", 2, (PFN_vkVoidFunction)t_vkCmdPushDescriptorSetKHR},
    {"vkCmdPushDescriptorSetWithTemplateKHR", 2, (PFN_vkVoidFunction)t_vkCmdPushDescriptorSetWithTemplateKHR},
    {"vkCmdBeginConditionalRenderingEXT", 2, (PFN_vkVoidFunction)t_vkCmdBeginConditionalRenderingEXT},
    {"vkCmdEndConditionalRenderingEXT", 2, (PFN_vkVoidFunction)t_vkCmdEndConditionalRenderingEXT},
    {"vkCreateDescriptorUpdateTemplateKHR", 2, (PFN_vkVoidFunction)t_vkCreateDescriptorUpdateTemplateKHR},
    {"vkDestroyDescriptorUpdateTemplateKHR", 2, (PFN_vkVoidFunction)t_vkDestroyDescriptorUpdateTemplateKHR},
    {"vkUpdateDescriptorSetWithTemplateKHR", 2, (PFN_vkVoidFunction)t_vkUpdateDescriptorSetWithTemplateKHR},
    {"vkCmdSetViewportWScalingNV", 2, (PFN_vkVoidFunction)t_vkCmdSetViewportWScalingNV},
    {"vkCmdSetDiscardRectangleEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDiscardRectangleEXT},
    {"vkCmdSetDiscardRectangleEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDiscardRectangleEnableEXT},
    {"vkCmdSetDiscardRectangleModeEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDiscardRectangleModeEXT},
    {"vkCreateRenderPass2KHR", 2, (PFN_vkVoidFunction)t_vkCreateRenderPass2KHR},
    {"vkCmdBeginRenderPass2KHR", 2, (PFN_vkVoidFunction)t_vkCmdBeginRenderPass2KHR},
    {"vkCmdNextSubpass2KHR", 2, (PFN_vkVoidFunction)t_vkCmdNextSubpass2KHR},
    {"vkCmdEndRenderPass2KHR", 2, (PFN_vkVoidFunction)t_vkCmdEndRenderPass2KHR},
    {"vkGetPhysicalDeviceExternalFencePropertiesKHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceExternalFencePropertiesKHR},
    {"vkImportFenceFdKHR", 2, (PFN_vkVoidFunction)t_vkImportFenceFdKHR},
    {"vkGetFenceFdKHR", 2, (PFN_vkVoidFunction)t_vkGetFenceFdKHR},
    {"vkEnumeratePhysicalDeviceQueueFamilyPerformanceQueryCountersKHR", 1, (PFN_vkVoidFunction)t_vkEnumeratePhysicalDeviceQueueFamilyPerformanceQueryCountersKHR},
    {"vkGetPhysicalDeviceQueueFamilyPerformanceQueryPassesKHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceQueueFamilyPerformanceQueryPassesKHR},
    {"vkAcquireProfilingLockKHR", 2, (PFN_vkVoidFunction)t_vkAcquireProfilingLockKHR},
    {"vkReleaseProfilingLockKHR", 2, (PFN_vkVoidFunction)t_vkReleaseProfilingLockKHR},
    {"vkCreateGpaSessionAMD", 2, (PFN_vkVoidFunction)t_vkCreateGpaSessionAMD},
    {"vkDestroyGpaSessionAMD", 2, (PFN_vkVoidFunction)t_vkDestroyGpaSessionAMD},
    {"vkSetGpaDeviceClockModeAMD", 2, (PFN_vkVoidFunction)t_vkSetGpaDeviceClockModeAMD},
    {"vkGetGpaDeviceClockInfoAMD", 2, (PFN_vkVoidFunction)t_vkGetGpaDeviceClockInfoAMD},
    {"vkCmdBeginGpaSessionAMD", 2, (PFN_vkVoidFunction)t_vkCmdBeginGpaSessionAMD},
    {"vkCmdEndGpaSessionAMD", 2, (PFN_vkVoidFunction)t_vkCmdEndGpaSessionAMD},
    {"vkCmdBeginGpaSampleAMD", 2, (PFN_vkVoidFunction)t_vkCmdBeginGpaSampleAMD},
    {"vkCmdEndGpaSampleAMD", 2, (PFN_vkVoidFunction)t_vkCmdEndGpaSampleAMD},
    {"vkGetGpaSessionStatusAMD", 2, (PFN_vkVoidFunction)t_vkGetGpaSessionStatusAMD},
    {"vkGetGpaSessionResultsAMD", 2, (PFN_vkVoidFunction)t_vkGetGpaSessionResultsAMD},
    {"vkResetGpaSessionAMD", 2, (PFN_vkVoidFunction)t_vkResetGpaSessionAMD},
    {"vkCmdCopyGpaSessionResultsAMD", 2, (PFN_vkVoidFunction)t_vkCmdCopyGpaSessionResultsAMD},
    {"vkWriteSamplerDescriptorsEXT", 2, (PFN_vkVoidFunction)t_vkWriteSamplerDescriptorsEXT},
    {"vkWriteResourceDescriptorsEXT", 2, (PFN_vkVoidFunction)t_vkWriteResourceDescriptorsEXT},
    {"vkCmdBindSamplerHeapEXT", 2, (PFN_vkVoidFunction)t_vkCmdBindSamplerHeapEXT},
    {"vkCmdBindResourceHeapEXT", 2, (PFN_vkVoidFunction)t_vkCmdBindResourceHeapEXT},
    {"vkCmdPushDataEXT", 2, (PFN_vkVoidFunction)t_vkCmdPushDataEXT},
    {"vkGetImageOpaqueCaptureDataEXT", 2, (PFN_vkVoidFunction)t_vkGetImageOpaqueCaptureDataEXT},
    {"vkGetPhysicalDeviceDescriptorSizeEXT", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceDescriptorSizeEXT},
    {"vkRegisterCustomBorderColorEXT", 2, (PFN_vkVoidFunction)t_vkRegisterCustomBorderColorEXT},
    {"vkUnregisterCustomBorderColorEXT", 2, (PFN_vkVoidFunction)t_vkUnregisterCustomBorderColorEXT},
    {"vkGetTensorOpaqueCaptureDataARM", 2, (PFN_vkVoidFunction)t_vkGetTensorOpaqueCaptureDataARM},
    {"vkCmdSetSampleLocationsEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetSampleLocationsEXT},
    {"vkGetPhysicalDeviceMultisamplePropertiesEXT", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceMultisamplePropertiesEXT},
    {"vkGetImageMemoryRequirements2KHR", 2, (PFN_vkVoidFunction)t_vkGetImageMemoryRequirements2KHR},
    {"vkGetBufferMemoryRequirements2KHR", 2, (PFN_vkVoidFunction)t_vkGetBufferMemoryRequirements2KHR},
    {"vkGetImageSparseMemoryRequirements2KHR", 2, (PFN_vkVoidFunction)t_vkGetImageSparseMemoryRequirements2KHR},
    {"vkCreateAccelerationStructureKHR", 2, (PFN_vkVoidFunction)t_vkCreateAccelerationStructureKHR},
    {"vkDestroyAccelerationStructureKHR", 2, (PFN_vkVoidFunction)t_vkDestroyAccelerationStructureKHR},
    {"vkCmdBuildAccelerationStructuresKHR", 2, (PFN_vkVoidFunction)t_vkCmdBuildAccelerationStructuresKHR},
    {"vkCmdBuildAccelerationStructuresIndirectKHR", 2, (PFN_vkVoidFunction)t_vkCmdBuildAccelerationStructuresIndirectKHR},
    {"vkBuildAccelerationStructuresKHR", 2, (PFN_vkVoidFunction)t_vkBuildAccelerationStructuresKHR},
    {"vkCopyAccelerationStructureKHR", 2, (PFN_vkVoidFunction)t_vkCopyAccelerationStructureKHR},
    {"vkCopyAccelerationStructureToMemoryKHR", 2, (PFN_vkVoidFunction)t_vkCopyAccelerationStructureToMemoryKHR},
    {"vkCopyMemoryToAccelerationStructureKHR", 2, (PFN_vkVoidFunction)t_vkCopyMemoryToAccelerationStructureKHR},
    {"vkWriteAccelerationStructuresPropertiesKHR", 2, (PFN_vkVoidFunction)t_vkWriteAccelerationStructuresPropertiesKHR},
    {"vkCmdCopyAccelerationStructureKHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyAccelerationStructureKHR},
    {"vkCmdCopyAccelerationStructureToMemoryKHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyAccelerationStructureToMemoryKHR},
    {"vkCmdCopyMemoryToAccelerationStructureKHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyMemoryToAccelerationStructureKHR},
    {"vkGetAccelerationStructureDeviceAddressKHR", 2, (PFN_vkVoidFunction)t_vkGetAccelerationStructureDeviceAddressKHR},
    {"vkCmdWriteAccelerationStructuresPropertiesKHR", 2, (PFN_vkVoidFunction)t_vkCmdWriteAccelerationStructuresPropertiesKHR},
    {"vkGetDeviceAccelerationStructureCompatibilityKHR", 2, (PFN_vkVoidFunction)t_vkGetDeviceAccelerationStructureCompatibilityKHR},
    {"vkGetAccelerationStructureBuildSizesKHR", 2, (PFN_vkVoidFunction)t_vkGetAccelerationStructureBuildSizesKHR},
    {"vkCmdTraceRaysKHR", 2, (PFN_vkVoidFunction)t_vkCmdTraceRaysKHR},
    {"vkCreateRayTracingPipelinesKHR", 2, (PFN_vkVoidFunction)t_vkCreateRayTracingPipelinesKHR},
    {"vkGetRayTracingShaderGroupHandlesKHR", 2, (PFN_vkVoidFunction)t_vkGetRayTracingShaderGroupHandlesKHR},
    {"vkGetRayTracingCaptureReplayShaderGroupHandlesKHR", 2, (PFN_vkVoidFunction)t_vkGetRayTracingCaptureReplayShaderGroupHandlesKHR},
    {"vkCmdTraceRaysIndirectKHR", 2, (PFN_vkVoidFunction)t_vkCmdTraceRaysIndirectKHR},
    {"vkGetRayTracingShaderGroupStackSizeKHR", 2, (PFN_vkVoidFunction)t_vkGetRayTracingShaderGroupStackSizeKHR},
    {"vkCmdSetRayTracingPipelineStackSizeKHR", 2, (PFN_vkVoidFunction)t_vkCmdSetRayTracingPipelineStackSizeKHR},
    {"vkCreateSamplerYcbcrConversionKHR", 2, (PFN_vkVoidFunction)t_vkCreateSamplerYcbcrConversionKHR},
    {"vkDestroySamplerYcbcrConversionKHR", 2, (PFN_vkVoidFunction)t_vkDestroySamplerYcbcrConversionKHR},
    {"vkBindBufferMemory2KHR", 2, (PFN_vkVoidFunction)t_vkBindBufferMemory2KHR},
    {"vkBindImageMemory2KHR", 2, (PFN_vkVoidFunction)t_vkBindImageMemory2KHR},
    {"vkGetImageDrmFormatModifierPropertiesEXT", 2, (PFN_vkVoidFunction)t_vkGetImageDrmFormatModifierPropertiesEXT},
    {"vkCreateValidationCacheEXT", 2, (PFN_vkVoidFunction)t_vkCreateValidationCacheEXT},
    {"vkDestroyValidationCacheEXT", 2, (PFN_vkVoidFunction)t_vkDestroyValidationCacheEXT},
    {"vkMergeValidationCachesEXT", 2, (PFN_vkVoidFunction)t_vkMergeValidationCachesEXT},
    {"vkGetValidationCacheDataEXT", 2, (PFN_vkVoidFunction)t_vkGetValidationCacheDataEXT},
    {"vkCmdBindShadingRateImageNV", 2, (PFN_vkVoidFunction)t_vkCmdBindShadingRateImageNV},
    {"vkCmdSetViewportShadingRatePaletteNV", 2, (PFN_vkVoidFunction)t_vkCmdSetViewportShadingRatePaletteNV},
    {"vkCmdSetCoarseSampleOrderNV", 2, (PFN_vkVoidFunction)t_vkCmdSetCoarseSampleOrderNV},
    {"vkCreateAccelerationStructureNV", 2, (PFN_vkVoidFunction)t_vkCreateAccelerationStructureNV},
    {"vkDestroyAccelerationStructureNV", 2, (PFN_vkVoidFunction)t_vkDestroyAccelerationStructureNV},
    {"vkGetAccelerationStructureMemoryRequirementsNV", 2, (PFN_vkVoidFunction)t_vkGetAccelerationStructureMemoryRequirementsNV},
    {"vkBindAccelerationStructureMemoryNV", 2, (PFN_vkVoidFunction)t_vkBindAccelerationStructureMemoryNV},
    {"vkCmdBuildAccelerationStructureNV", 2, (PFN_vkVoidFunction)t_vkCmdBuildAccelerationStructureNV},
    {"vkCmdCopyAccelerationStructureNV", 2, (PFN_vkVoidFunction)t_vkCmdCopyAccelerationStructureNV},
    {"vkCmdTraceRaysNV", 2, (PFN_vkVoidFunction)t_vkCmdTraceRaysNV},
    {"vkCreateRayTracingPipelinesNV", 2, (PFN_vkVoidFunction)t_vkCreateRayTracingPipelinesNV},
    {"vkGetRayTracingShaderGroupHandlesNV", 2, (PFN_vkVoidFunction)t_vkGetRayTracingShaderGroupHandlesNV},
    {"vkGetAccelerationStructureHandleNV", 2, (PFN_vkVoidFunction)t_vkGetAccelerationStructureHandleNV},
    {"vkCmdWriteAccelerationStructuresPropertiesNV", 2, (PFN_vkVoidFunction)t_vkCmdWriteAccelerationStructuresPropertiesNV},
    {"vkCompileDeferredNV", 2, (PFN_vkVoidFunction)t_vkCompileDeferredNV},
    {"vkGetDescriptorSetLayoutSupportKHR", 2, (PFN_vkVoidFunction)t_vkGetDescriptorSetLayoutSupportKHR},
    {"vkCmdDrawIndirectCountKHR", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndirectCountKHR},
    {"vkCmdDrawIndexedIndirectCountKHR", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndexedIndirectCountKHR},
    {"vkGetMemoryHostPointerPropertiesEXT", 2, (PFN_vkVoidFunction)t_vkGetMemoryHostPointerPropertiesEXT},
    {"vkCmdWriteBufferMarkerAMD", 2, (PFN_vkVoidFunction)t_vkCmdWriteBufferMarkerAMD},
    {"vkCmdWriteBufferMarker2AMD", 2, (PFN_vkVoidFunction)t_vkCmdWriteBufferMarker2AMD},
    {"vkGetPhysicalDeviceCalibrateableTimeDomainsEXT", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceCalibrateableTimeDomainsEXT},
    {"vkGetCalibratedTimestampsEXT", 2, (PFN_vkVoidFunction)t_vkGetCalibratedTimestampsEXT},
    {"vkCmdDrawMeshTasksNV", 2, (PFN_vkVoidFunction)t_vkCmdDrawMeshTasksNV},
    {"vkCmdDrawMeshTasksIndirectNV", 2, (PFN_vkVoidFunction)t_vkCmdDrawMeshTasksIndirectNV},
    {"vkCmdDrawMeshTasksIndirectCountNV", 2, (PFN_vkVoidFunction)t_vkCmdDrawMeshTasksIndirectCountNV},
    {"vkCmdSetExclusiveScissorEnableNV", 2, (PFN_vkVoidFunction)t_vkCmdSetExclusiveScissorEnableNV},
    {"vkCmdSetExclusiveScissorNV", 2, (PFN_vkVoidFunction)t_vkCmdSetExclusiveScissorNV},
    {"vkCmdSetCheckpointNV", 2, (PFN_vkVoidFunction)t_vkCmdSetCheckpointNV},
    {"vkGetQueueCheckpointDataNV", 2, (PFN_vkVoidFunction)t_vkGetQueueCheckpointDataNV},
    {"vkGetQueueCheckpointData2NV", 2, (PFN_vkVoidFunction)t_vkGetQueueCheckpointData2NV},
    {"vkGetSemaphoreCounterValueKHR", 2, (PFN_vkVoidFunction)t_vkGetSemaphoreCounterValueKHR},
    {"vkWaitSemaphoresKHR", 2, (PFN_vkVoidFunction)t_vkWaitSemaphoresKHR},
    {"vkSignalSemaphoreKHR", 2, (PFN_vkVoidFunction)t_vkSignalSemaphoreKHR},
    {"vkInitializePerformanceApiINTEL", 2, (PFN_vkVoidFunction)t_vkInitializePerformanceApiINTEL},
    {"vkUninitializePerformanceApiINTEL", 2, (PFN_vkVoidFunction)t_vkUninitializePerformanceApiINTEL},
    {"vkCmdSetPerformanceMarkerINTEL", 2, (PFN_vkVoidFunction)t_vkCmdSetPerformanceMarkerINTEL},
    {"vkCmdSetPerformanceStreamMarkerINTEL", 2, (PFN_vkVoidFunction)t_vkCmdSetPerformanceStreamMarkerINTEL},
    {"vkCmdSetPerformanceOverrideINTEL", 2, (PFN_vkVoidFunction)t_vkCmdSetPerformanceOverrideINTEL},
    {"vkAcquirePerformanceConfigurationINTEL", 2, (PFN_vkVoidFunction)t_vkAcquirePerformanceConfigurationINTEL},
    {"vkReleasePerformanceConfigurationINTEL", 2, (PFN_vkVoidFunction)t_vkReleasePerformanceConfigurationINTEL},
    {"vkQueueSetPerformanceConfigurationINTEL", 2, (PFN_vkVoidFunction)t_vkQueueSetPerformanceConfigurationINTEL},
    {"vkGetPerformanceParameterINTEL", 2, (PFN_vkVoidFunction)t_vkGetPerformanceParameterINTEL},
    {"vkGetPhysicalDeviceFragmentShadingRatesKHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceFragmentShadingRatesKHR},
    {"vkCmdSetFragmentShadingRateKHR", 2, (PFN_vkVoidFunction)t_vkCmdSetFragmentShadingRateKHR},
    {"vkCmdSetRenderingAttachmentLocationsKHR", 2, (PFN_vkVoidFunction)t_vkCmdSetRenderingAttachmentLocationsKHR},
    {"vkCmdSetRenderingInputAttachmentIndicesKHR", 2, (PFN_vkVoidFunction)t_vkCmdSetRenderingInputAttachmentIndicesKHR},
    {"vkGetBufferDeviceAddressEXT", 2, (PFN_vkVoidFunction)t_vkGetBufferDeviceAddressEXT},
    {"vkGetPhysicalDeviceToolPropertiesEXT", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceToolPropertiesEXT},
    {"vkGetPhysicalDeviceCooperativeMatrixPropertiesNV", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceCooperativeMatrixPropertiesNV},
    {"vkGetPhysicalDeviceSupportedFramebufferMixedSamplesCombinationsNV", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceSupportedFramebufferMixedSamplesCombinationsNV},
    {"vkGetBufferDeviceAddressKHR", 2, (PFN_vkVoidFunction)t_vkGetBufferDeviceAddressKHR},
    {"vkGetBufferOpaqueCaptureAddressKHR", 2, (PFN_vkVoidFunction)t_vkGetBufferOpaqueCaptureAddressKHR},
    {"vkGetDeviceMemoryOpaqueCaptureAddressKHR", 2, (PFN_vkVoidFunction)t_vkGetDeviceMemoryOpaqueCaptureAddressKHR},
    {"vkCmdSetLineStippleEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetLineStippleEXT},
    {"vkResetQueryPoolEXT", 2, (PFN_vkVoidFunction)t_vkResetQueryPoolEXT},
    {"vkCmdSetCullModeEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetCullModeEXT},
    {"vkCmdSetFrontFaceEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetFrontFaceEXT},
    {"vkCmdSetPrimitiveTopologyEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetPrimitiveTopologyEXT},
    {"vkCmdSetViewportWithCountEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetViewportWithCountEXT},
    {"vkCmdSetScissorWithCountEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetScissorWithCountEXT},
    {"vkCmdBindVertexBuffers2EXT", 2, (PFN_vkVoidFunction)t_vkCmdBindVertexBuffers2EXT},
    {"vkCmdSetDepthTestEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthTestEnableEXT},
    {"vkCmdSetDepthWriteEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthWriteEnableEXT},
    {"vkCmdSetDepthCompareOpEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthCompareOpEXT},
    {"vkCmdSetDepthBoundsTestEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthBoundsTestEnableEXT},
    {"vkCmdSetStencilTestEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetStencilTestEnableEXT},
    {"vkCmdSetStencilOpEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetStencilOpEXT},
    {"vkCreateDeferredOperationKHR", 2, (PFN_vkVoidFunction)t_vkCreateDeferredOperationKHR},
    {"vkDestroyDeferredOperationKHR", 2, (PFN_vkVoidFunction)t_vkDestroyDeferredOperationKHR},
    {"vkGetDeferredOperationMaxConcurrencyKHR", 2, (PFN_vkVoidFunction)t_vkGetDeferredOperationMaxConcurrencyKHR},
    {"vkGetDeferredOperationResultKHR", 2, (PFN_vkVoidFunction)t_vkGetDeferredOperationResultKHR},
    {"vkDeferredOperationJoinKHR", 2, (PFN_vkVoidFunction)t_vkDeferredOperationJoinKHR},
    {"vkGetPipelineExecutablePropertiesKHR", 2, (PFN_vkVoidFunction)t_vkGetPipelineExecutablePropertiesKHR},
    {"vkGetPipelineExecutableStatisticsKHR", 2, (PFN_vkVoidFunction)t_vkGetPipelineExecutableStatisticsKHR},
    {"vkGetPipelineExecutableInternalRepresentationsKHR", 2, (PFN_vkVoidFunction)t_vkGetPipelineExecutableInternalRepresentationsKHR},
    {"vkCopyMemoryToImageEXT", 2, (PFN_vkVoidFunction)t_vkCopyMemoryToImageEXT},
    {"vkCopyImageToMemoryEXT", 2, (PFN_vkVoidFunction)t_vkCopyImageToMemoryEXT},
    {"vkCopyImageToImageEXT", 2, (PFN_vkVoidFunction)t_vkCopyImageToImageEXT},
    {"vkTransitionImageLayoutEXT", 2, (PFN_vkVoidFunction)t_vkTransitionImageLayoutEXT},
    {"vkGetImageSubresourceLayout2EXT", 2, (PFN_vkVoidFunction)t_vkGetImageSubresourceLayout2EXT},
    {"vkMapMemory2KHR", 2, (PFN_vkVoidFunction)t_vkMapMemory2KHR},
    {"vkUnmapMemory2KHR", 2, (PFN_vkVoidFunction)t_vkUnmapMemory2KHR},
    {"vkGetGeneratedCommandsMemoryRequirementsNV", 2, (PFN_vkVoidFunction)t_vkGetGeneratedCommandsMemoryRequirementsNV},
    {"vkCmdPreprocessGeneratedCommandsNV", 2, (PFN_vkVoidFunction)t_vkCmdPreprocessGeneratedCommandsNV},
    {"vkCmdExecuteGeneratedCommandsNV", 2, (PFN_vkVoidFunction)t_vkCmdExecuteGeneratedCommandsNV},
    {"vkCmdBindPipelineShaderGroupNV", 2, (PFN_vkVoidFunction)t_vkCmdBindPipelineShaderGroupNV},
    {"vkCreateIndirectCommandsLayoutNV", 2, (PFN_vkVoidFunction)t_vkCreateIndirectCommandsLayoutNV},
    {"vkDestroyIndirectCommandsLayoutNV", 2, (PFN_vkVoidFunction)t_vkDestroyIndirectCommandsLayoutNV},
    {"vkCmdSetDepthBias2EXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthBias2EXT},
    {"vkCreatePrivateDataSlotEXT", 2, (PFN_vkVoidFunction)t_vkCreatePrivateDataSlotEXT},
    {"vkDestroyPrivateDataSlotEXT", 2, (PFN_vkVoidFunction)t_vkDestroyPrivateDataSlotEXT},
    {"vkSetPrivateDataEXT", 2, (PFN_vkVoidFunction)t_vkSetPrivateDataEXT},
    {"vkGetPrivateDataEXT", 2, (PFN_vkVoidFunction)t_vkGetPrivateDataEXT},
    {"vkGetPhysicalDeviceVideoEncodeQualityLevelPropertiesKHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceVideoEncodeQualityLevelPropertiesKHR},
    {"vkGetEncodedVideoSessionParametersKHR", 2, (PFN_vkVoidFunction)t_vkGetEncodedVideoSessionParametersKHR},
    {"vkCmdEncodeVideoKHR", 2, (PFN_vkVoidFunction)t_vkCmdEncodeVideoKHR},
    {"vkQueueSetPerfHintQCOM", 2, (PFN_vkVoidFunction)t_vkQueueSetPerfHintQCOM},
    {"vkCmdDispatchTileQCOM", 2, (PFN_vkVoidFunction)t_vkCmdDispatchTileQCOM},
    {"vkCmdBeginPerTileExecutionQCOM", 2, (PFN_vkVoidFunction)t_vkCmdBeginPerTileExecutionQCOM},
    {"vkCmdEndPerTileExecutionQCOM", 2, (PFN_vkVoidFunction)t_vkCmdEndPerTileExecutionQCOM},
    {"vkCmdSetEvent2KHR", 2, (PFN_vkVoidFunction)t_vkCmdSetEvent2KHR},
    {"vkCmdResetEvent2KHR", 2, (PFN_vkVoidFunction)t_vkCmdResetEvent2KHR},
    {"vkCmdWaitEvents2KHR", 2, (PFN_vkVoidFunction)t_vkCmdWaitEvents2KHR},
    {"vkCmdPipelineBarrier2KHR", 2, (PFN_vkVoidFunction)t_vkCmdPipelineBarrier2KHR},
    {"vkCmdWriteTimestamp2KHR", 2, (PFN_vkVoidFunction)t_vkCmdWriteTimestamp2KHR},
    {"vkQueueSubmit2KHR", 2, (PFN_vkVoidFunction)h_vkQueueSubmit2},
    {"vkGetDescriptorSetLayoutSizeEXT", 2, (PFN_vkVoidFunction)t_vkGetDescriptorSetLayoutSizeEXT},
    {"vkGetDescriptorSetLayoutBindingOffsetEXT", 2, (PFN_vkVoidFunction)t_vkGetDescriptorSetLayoutBindingOffsetEXT},
    {"vkGetDescriptorEXT", 2, (PFN_vkVoidFunction)t_vkGetDescriptorEXT},
    {"vkCmdBindDescriptorBuffersEXT", 2, (PFN_vkVoidFunction)t_vkCmdBindDescriptorBuffersEXT},
    {"vkCmdSetDescriptorBufferOffsetsEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDescriptorBufferOffsetsEXT},
    {"vkCmdBindDescriptorBufferEmbeddedSamplersEXT", 2, (PFN_vkVoidFunction)t_vkCmdBindDescriptorBufferEmbeddedSamplersEXT},
    {"vkGetBufferOpaqueCaptureDescriptorDataEXT", 2, (PFN_vkVoidFunction)t_vkGetBufferOpaqueCaptureDescriptorDataEXT},
    {"vkGetImageOpaqueCaptureDescriptorDataEXT", 2, (PFN_vkVoidFunction)t_vkGetImageOpaqueCaptureDescriptorDataEXT},
    {"vkGetImageViewOpaqueCaptureDescriptorDataEXT", 2, (PFN_vkVoidFunction)t_vkGetImageViewOpaqueCaptureDescriptorDataEXT},
    {"vkGetSamplerOpaqueCaptureDescriptorDataEXT", 2, (PFN_vkVoidFunction)t_vkGetSamplerOpaqueCaptureDescriptorDataEXT},
    {"vkGetAccelerationStructureOpaqueCaptureDescriptorDataEXT", 2, (PFN_vkVoidFunction)t_vkGetAccelerationStructureOpaqueCaptureDescriptorDataEXT},
    {"vkCmdBindIndexBuffer3KHR", 2, (PFN_vkVoidFunction)t_vkCmdBindIndexBuffer3KHR},
    {"vkCmdBindVertexBuffers3KHR", 2, (PFN_vkVoidFunction)t_vkCmdBindVertexBuffers3KHR},
    {"vkCmdDrawIndirect2KHR", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndirect2KHR},
    {"vkCmdDrawIndexedIndirect2KHR", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndexedIndirect2KHR},
    {"vkCmdDispatchIndirect2KHR", 2, (PFN_vkVoidFunction)t_vkCmdDispatchIndirect2KHR},
    {"vkCmdCopyMemoryKHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyMemoryKHR},
    {"vkCmdCopyMemoryToImageKHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyMemoryToImageKHR},
    {"vkCmdCopyImageToMemoryKHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyImageToMemoryKHR},
    {"vkCmdUpdateMemoryKHR", 2, (PFN_vkVoidFunction)t_vkCmdUpdateMemoryKHR},
    {"vkCmdFillMemoryKHR", 2, (PFN_vkVoidFunction)t_vkCmdFillMemoryKHR},
    {"vkCmdCopyQueryPoolResultsToMemoryKHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyQueryPoolResultsToMemoryKHR},
    {"vkCmdDrawIndirectCount2KHR", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndirectCount2KHR},
    {"vkCmdDrawIndexedIndirectCount2KHR", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndexedIndirectCount2KHR},
    {"vkCmdBeginConditionalRendering2EXT", 2, (PFN_vkVoidFunction)t_vkCmdBeginConditionalRendering2EXT},
    {"vkCmdBindTransformFeedbackBuffers2EXT", 2, (PFN_vkVoidFunction)t_vkCmdBindTransformFeedbackBuffers2EXT},
    {"vkCmdBeginTransformFeedback2EXT", 2, (PFN_vkVoidFunction)t_vkCmdBeginTransformFeedback2EXT},
    {"vkCmdEndTransformFeedback2EXT", 2, (PFN_vkVoidFunction)t_vkCmdEndTransformFeedback2EXT},
    {"vkCmdDrawIndirectByteCount2EXT", 2, (PFN_vkVoidFunction)t_vkCmdDrawIndirectByteCount2EXT},
    {"vkCmdDrawMeshTasksIndirect2EXT", 2, (PFN_vkVoidFunction)t_vkCmdDrawMeshTasksIndirect2EXT},
    {"vkCmdDrawMeshTasksIndirectCount2EXT", 2, (PFN_vkVoidFunction)t_vkCmdDrawMeshTasksIndirectCount2EXT},
    {"vkCmdWriteMarkerToMemoryAMD", 2, (PFN_vkVoidFunction)t_vkCmdWriteMarkerToMemoryAMD},
    {"vkCreateAccelerationStructure2KHR", 2, (PFN_vkVoidFunction)t_vkCreateAccelerationStructure2KHR},
    {"vkCmdSetFragmentShadingRateEnumNV", 2, (PFN_vkVoidFunction)t_vkCmdSetFragmentShadingRateEnumNV},
    {"vkCmdDrawMeshTasksEXT", 2, (PFN_vkVoidFunction)t_vkCmdDrawMeshTasksEXT},
    {"vkCmdDrawMeshTasksIndirectEXT", 2, (PFN_vkVoidFunction)t_vkCmdDrawMeshTasksIndirectEXT},
    {"vkCmdDrawMeshTasksIndirectCountEXT", 2, (PFN_vkVoidFunction)t_vkCmdDrawMeshTasksIndirectCountEXT},
    {"vkCmdCopyBuffer2KHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyBuffer2KHR},
    {"vkCmdCopyImage2KHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyImage2KHR},
    {"vkCmdCopyBufferToImage2KHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyBufferToImage2KHR},
    {"vkCmdCopyImageToBuffer2KHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyImageToBuffer2KHR},
    {"vkCmdBlitImage2KHR", 2, (PFN_vkVoidFunction)t_vkCmdBlitImage2KHR},
    {"vkCmdResolveImage2KHR", 2, (PFN_vkVoidFunction)t_vkCmdResolveImage2KHR},
    {"vkGetDeviceFaultInfoEXT", 2, (PFN_vkVoidFunction)t_vkGetDeviceFaultInfoEXT},
    {"vkCmdSetVertexInputEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetVertexInputEXT},
    {"vkGetDeviceSubpassShadingMaxWorkgroupSizeHUAWEI", 2, (PFN_vkVoidFunction)t_vkGetDeviceSubpassShadingMaxWorkgroupSizeHUAWEI},
    {"vkCmdSubpassShadingHUAWEI", 2, (PFN_vkVoidFunction)t_vkCmdSubpassShadingHUAWEI},
    {"vkCmdBindInvocationMaskHUAWEI", 2, (PFN_vkVoidFunction)t_vkCmdBindInvocationMaskHUAWEI},
    {"vkGetMemoryRemoteAddressNV", 2, (PFN_vkVoidFunction)t_vkGetMemoryRemoteAddressNV},
    {"vkGetPipelinePropertiesEXT", 2, (PFN_vkVoidFunction)t_vkGetPipelinePropertiesEXT},
    {"vkCmdSetPatchControlPointsEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetPatchControlPointsEXT},
    {"vkCmdSetRasterizerDiscardEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetRasterizerDiscardEnableEXT},
    {"vkCmdSetDepthBiasEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthBiasEnableEXT},
    {"vkCmdSetLogicOpEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetLogicOpEXT},
    {"vkCmdSetPrimitiveRestartEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetPrimitiveRestartEnableEXT},
    {"vkCmdSetColorWriteEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetColorWriteEnableEXT},
    {"vkCmdTraceRaysIndirect2KHR", 2, (PFN_vkVoidFunction)t_vkCmdTraceRaysIndirect2KHR},
    {"vkCmdDrawMultiEXT", 2, (PFN_vkVoidFunction)t_vkCmdDrawMultiEXT},
    {"vkCmdDrawMultiIndexedEXT", 2, (PFN_vkVoidFunction)t_vkCmdDrawMultiIndexedEXT},
    {"vkCreateMicromapEXT", 2, (PFN_vkVoidFunction)t_vkCreateMicromapEXT},
    {"vkDestroyMicromapEXT", 2, (PFN_vkVoidFunction)t_vkDestroyMicromapEXT},
    {"vkCmdBuildMicromapsEXT", 2, (PFN_vkVoidFunction)t_vkCmdBuildMicromapsEXT},
    {"vkBuildMicromapsEXT", 2, (PFN_vkVoidFunction)t_vkBuildMicromapsEXT},
    {"vkCopyMicromapEXT", 2, (PFN_vkVoidFunction)t_vkCopyMicromapEXT},
    {"vkCopyMicromapToMemoryEXT", 2, (PFN_vkVoidFunction)t_vkCopyMicromapToMemoryEXT},
    {"vkCopyMemoryToMicromapEXT", 2, (PFN_vkVoidFunction)t_vkCopyMemoryToMicromapEXT},
    {"vkWriteMicromapsPropertiesEXT", 2, (PFN_vkVoidFunction)t_vkWriteMicromapsPropertiesEXT},
    {"vkCmdCopyMicromapEXT", 2, (PFN_vkVoidFunction)t_vkCmdCopyMicromapEXT},
    {"vkCmdCopyMicromapToMemoryEXT", 2, (PFN_vkVoidFunction)t_vkCmdCopyMicromapToMemoryEXT},
    {"vkCmdCopyMemoryToMicromapEXT", 2, (PFN_vkVoidFunction)t_vkCmdCopyMemoryToMicromapEXT},
    {"vkCmdWriteMicromapsPropertiesEXT", 2, (PFN_vkVoidFunction)t_vkCmdWriteMicromapsPropertiesEXT},
    {"vkGetDeviceMicromapCompatibilityEXT", 2, (PFN_vkVoidFunction)t_vkGetDeviceMicromapCompatibilityEXT},
    {"vkGetMicromapBuildSizesEXT", 2, (PFN_vkVoidFunction)t_vkGetMicromapBuildSizesEXT},
    {"vkCmdDrawClusterHUAWEI", 2, (PFN_vkVoidFunction)t_vkCmdDrawClusterHUAWEI},
    {"vkCmdDrawClusterIndirectHUAWEI", 2, (PFN_vkVoidFunction)t_vkCmdDrawClusterIndirectHUAWEI},
    {"vkSetDeviceMemoryPriorityEXT", 2, (PFN_vkVoidFunction)t_vkSetDeviceMemoryPriorityEXT},
    {"vkGetDeviceBufferMemoryRequirementsKHR", 2, (PFN_vkVoidFunction)t_vkGetDeviceBufferMemoryRequirementsKHR},
    {"vkGetDeviceImageMemoryRequirementsKHR", 2, (PFN_vkVoidFunction)t_vkGetDeviceImageMemoryRequirementsKHR},
    {"vkGetDeviceImageSparseMemoryRequirementsKHR", 2, (PFN_vkVoidFunction)t_vkGetDeviceImageSparseMemoryRequirementsKHR},
    {"vkCmdSetDispatchParametersARM", 2, (PFN_vkVoidFunction)t_vkCmdSetDispatchParametersARM},
    {"vkGetDescriptorSetLayoutHostMappingInfoVALVE", 2, (PFN_vkVoidFunction)t_vkGetDescriptorSetLayoutHostMappingInfoVALVE},
    {"vkGetDescriptorSetHostMappingVALVE", 2, (PFN_vkVoidFunction)t_vkGetDescriptorSetHostMappingVALVE},
    {"vkCmdCopyMemoryIndirectNV", 2, (PFN_vkVoidFunction)t_vkCmdCopyMemoryIndirectNV},
    {"vkCmdCopyMemoryToImageIndirectNV", 2, (PFN_vkVoidFunction)t_vkCmdCopyMemoryToImageIndirectNV},
    {"vkCmdDecompressMemoryNV", 2, (PFN_vkVoidFunction)t_vkCmdDecompressMemoryNV},
    {"vkCmdDecompressMemoryIndirectCountNV", 2, (PFN_vkVoidFunction)t_vkCmdDecompressMemoryIndirectCountNV},
    {"vkGetPipelineIndirectMemoryRequirementsNV", 2, (PFN_vkVoidFunction)t_vkGetPipelineIndirectMemoryRequirementsNV},
    {"vkCmdUpdatePipelineIndirectBufferNV", 2, (PFN_vkVoidFunction)t_vkCmdUpdatePipelineIndirectBufferNV},
    {"vkGetPipelineIndirectDeviceAddressNV", 2, (PFN_vkVoidFunction)t_vkGetPipelineIndirectDeviceAddressNV},
    {"vkGetApplicationDriverStateDataNV", 1, (PFN_vkVoidFunction)t_vkGetApplicationDriverStateDataNV},
    {"vkRestoreApplicationDriverStateNV", 1, (PFN_vkVoidFunction)t_vkRestoreApplicationDriverStateNV},
    {"vkCmdSetDepthClampEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthClampEnableEXT},
    {"vkCmdSetPolygonModeEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetPolygonModeEXT},
    {"vkCmdSetRasterizationSamplesEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetRasterizationSamplesEXT},
    {"vkCmdSetSampleMaskEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetSampleMaskEXT},
    {"vkCmdSetAlphaToCoverageEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetAlphaToCoverageEnableEXT},
    {"vkCmdSetAlphaToOneEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetAlphaToOneEnableEXT},
    {"vkCmdSetLogicOpEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetLogicOpEnableEXT},
    {"vkCmdSetColorBlendEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetColorBlendEnableEXT},
    {"vkCmdSetColorBlendEquationEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetColorBlendEquationEXT},
    {"vkCmdSetColorWriteMaskEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetColorWriteMaskEXT},
    {"vkCmdSetTessellationDomainOriginEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetTessellationDomainOriginEXT},
    {"vkCmdSetRasterizationStreamEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetRasterizationStreamEXT},
    {"vkCmdSetConservativeRasterizationModeEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetConservativeRasterizationModeEXT},
    {"vkCmdSetExtraPrimitiveOverestimationSizeEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetExtraPrimitiveOverestimationSizeEXT},
    {"vkCmdSetDepthClipEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthClipEnableEXT},
    {"vkCmdSetSampleLocationsEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetSampleLocationsEnableEXT},
    {"vkCmdSetColorBlendAdvancedEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetColorBlendAdvancedEXT},
    {"vkCmdSetProvokingVertexModeEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetProvokingVertexModeEXT},
    {"vkCmdSetLineRasterizationModeEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetLineRasterizationModeEXT},
    {"vkCmdSetLineStippleEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetLineStippleEnableEXT},
    {"vkCmdSetDepthClipNegativeOneToOneEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthClipNegativeOneToOneEXT},
    {"vkCmdSetViewportWScalingEnableNV", 2, (PFN_vkVoidFunction)t_vkCmdSetViewportWScalingEnableNV},
    {"vkCmdSetViewportSwizzleNV", 2, (PFN_vkVoidFunction)t_vkCmdSetViewportSwizzleNV},
    {"vkCmdSetCoverageToColorEnableNV", 2, (PFN_vkVoidFunction)t_vkCmdSetCoverageToColorEnableNV},
    {"vkCmdSetCoverageToColorLocationNV", 2, (PFN_vkVoidFunction)t_vkCmdSetCoverageToColorLocationNV},
    {"vkCmdSetCoverageModulationModeNV", 2, (PFN_vkVoidFunction)t_vkCmdSetCoverageModulationModeNV},
    {"vkCmdSetCoverageModulationTableEnableNV", 2, (PFN_vkVoidFunction)t_vkCmdSetCoverageModulationTableEnableNV},
    {"vkCmdSetCoverageModulationTableNV", 2, (PFN_vkVoidFunction)t_vkCmdSetCoverageModulationTableNV},
    {"vkCmdSetShadingRateImageEnableNV", 2, (PFN_vkVoidFunction)t_vkCmdSetShadingRateImageEnableNV},
    {"vkCmdSetRepresentativeFragmentTestEnableNV", 2, (PFN_vkVoidFunction)t_vkCmdSetRepresentativeFragmentTestEnableNV},
    {"vkCmdSetCoverageReductionModeNV", 2, (PFN_vkVoidFunction)t_vkCmdSetCoverageReductionModeNV},
    {"vkCreateTensorARM", 2, (PFN_vkVoidFunction)t_vkCreateTensorARM},
    {"vkDestroyTensorARM", 2, (PFN_vkVoidFunction)t_vkDestroyTensorARM},
    {"vkCreateTensorViewARM", 2, (PFN_vkVoidFunction)t_vkCreateTensorViewARM},
    {"vkDestroyTensorViewARM", 2, (PFN_vkVoidFunction)t_vkDestroyTensorViewARM},
    {"vkGetTensorMemoryRequirementsARM", 2, (PFN_vkVoidFunction)t_vkGetTensorMemoryRequirementsARM},
    {"vkBindTensorMemoryARM", 2, (PFN_vkVoidFunction)t_vkBindTensorMemoryARM},
    {"vkGetDeviceTensorMemoryRequirementsARM", 2, (PFN_vkVoidFunction)t_vkGetDeviceTensorMemoryRequirementsARM},
    {"vkCmdCopyTensorARM", 2, (PFN_vkVoidFunction)t_vkCmdCopyTensorARM},
    {"vkGetPhysicalDeviceExternalTensorPropertiesARM", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceExternalTensorPropertiesARM},
    {"vkGetTensorOpaqueCaptureDescriptorDataARM", 2, (PFN_vkVoidFunction)t_vkGetTensorOpaqueCaptureDescriptorDataARM},
    {"vkGetTensorViewOpaqueCaptureDescriptorDataARM", 2, (PFN_vkVoidFunction)t_vkGetTensorViewOpaqueCaptureDescriptorDataARM},
    {"vkGetShaderModuleIdentifierEXT", 2, (PFN_vkVoidFunction)t_vkGetShaderModuleIdentifierEXT},
    {"vkGetShaderModuleCreateInfoIdentifierEXT", 2, (PFN_vkVoidFunction)t_vkGetShaderModuleCreateInfoIdentifierEXT},
    {"vkGetPhysicalDeviceOpticalFlowImageFormatsNV", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceOpticalFlowImageFormatsNV},
    {"vkCreateOpticalFlowSessionNV", 2, (PFN_vkVoidFunction)t_vkCreateOpticalFlowSessionNV},
    {"vkDestroyOpticalFlowSessionNV", 2, (PFN_vkVoidFunction)t_vkDestroyOpticalFlowSessionNV},
    {"vkBindOpticalFlowSessionImageNV", 2, (PFN_vkVoidFunction)t_vkBindOpticalFlowSessionImageNV},
    {"vkCmdOpticalFlowExecuteNV", 2, (PFN_vkVoidFunction)t_vkCmdOpticalFlowExecuteNV},
    {"vkCmdBindIndexBuffer2KHR", 2, (PFN_vkVoidFunction)t_vkCmdBindIndexBuffer2KHR},
    {"vkGetRenderingAreaGranularityKHR", 2, (PFN_vkVoidFunction)t_vkGetRenderingAreaGranularityKHR},
    {"vkGetDeviceImageSubresourceLayoutKHR", 2, (PFN_vkVoidFunction)t_vkGetDeviceImageSubresourceLayoutKHR},
    {"vkGetImageSubresourceLayout2KHR", 2, (PFN_vkVoidFunction)t_vkGetImageSubresourceLayout2KHR},
    {"vkCreateShadersEXT", 2, (PFN_vkVoidFunction)t_vkCreateShadersEXT},
    {"vkDestroyShaderEXT", 2, (PFN_vkVoidFunction)t_vkDestroyShaderEXT},
    {"vkGetShaderBinaryDataEXT", 2, (PFN_vkVoidFunction)t_vkGetShaderBinaryDataEXT},
    {"vkCmdBindShadersEXT", 2, (PFN_vkVoidFunction)t_vkCmdBindShadersEXT},
    {"vkCmdSetDepthClampRangeEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDepthClampRangeEXT},
    {"vkCreatePipelineBinariesKHR", 2, (PFN_vkVoidFunction)t_vkCreatePipelineBinariesKHR},
    {"vkDestroyPipelineBinaryKHR", 2, (PFN_vkVoidFunction)t_vkDestroyPipelineBinaryKHR},
    {"vkGetPipelineKeyKHR", 2, (PFN_vkVoidFunction)t_vkGetPipelineKeyKHR},
    {"vkGetPipelineBinaryDataKHR", 2, (PFN_vkVoidFunction)t_vkGetPipelineBinaryDataKHR},
    {"vkReleaseCapturedPipelineDataKHR", 2, (PFN_vkVoidFunction)t_vkReleaseCapturedPipelineDataKHR},
    {"vkGetFramebufferTilePropertiesQCOM", 2, (PFN_vkVoidFunction)t_vkGetFramebufferTilePropertiesQCOM},
    {"vkGetDynamicRenderingTilePropertiesQCOM", 2, (PFN_vkVoidFunction)t_vkGetDynamicRenderingTilePropertiesQCOM},
    {"vkGetPhysicalDeviceCooperativeVectorPropertiesNV", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceCooperativeVectorPropertiesNV},
    {"vkConvertCooperativeVectorMatrixNV", 2, (PFN_vkVoidFunction)t_vkConvertCooperativeVectorMatrixNV},
    {"vkCmdConvertCooperativeVectorMatrixNV", 2, (PFN_vkVoidFunction)t_vkCmdConvertCooperativeVectorMatrixNV},
    {"vkGetPhysicalDeviceCooperativeMatrixPropertiesKHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceCooperativeMatrixPropertiesKHR},
    {"vkCreateDataGraphPipelinesARM", 2, (PFN_vkVoidFunction)t_vkCreateDataGraphPipelinesARM},
    {"vkCreateDataGraphPipelineSessionARM", 2, (PFN_vkVoidFunction)t_vkCreateDataGraphPipelineSessionARM},
    {"vkGetDataGraphPipelineSessionBindPointRequirementsARM", 2, (PFN_vkVoidFunction)t_vkGetDataGraphPipelineSessionBindPointRequirementsARM},
    {"vkGetDataGraphPipelineSessionMemoryRequirementsARM", 2, (PFN_vkVoidFunction)t_vkGetDataGraphPipelineSessionMemoryRequirementsARM},
    {"vkBindDataGraphPipelineSessionMemoryARM", 2, (PFN_vkVoidFunction)t_vkBindDataGraphPipelineSessionMemoryARM},
    {"vkDestroyDataGraphPipelineSessionARM", 2, (PFN_vkVoidFunction)t_vkDestroyDataGraphPipelineSessionARM},
    {"vkCmdDispatchDataGraphARM", 2, (PFN_vkVoidFunction)t_vkCmdDispatchDataGraphARM},
    {"vkGetDataGraphPipelineAvailablePropertiesARM", 2, (PFN_vkVoidFunction)t_vkGetDataGraphPipelineAvailablePropertiesARM},
    {"vkGetDataGraphPipelinePropertiesARM", 2, (PFN_vkVoidFunction)t_vkGetDataGraphPipelinePropertiesARM},
    {"vkGetPhysicalDeviceQueueFamilyDataGraphPropertiesARM", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceQueueFamilyDataGraphPropertiesARM},
    {"vkGetPhysicalDeviceQueueFamilyDataGraphProcessingEnginePropertiesARM", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceQueueFamilyDataGraphProcessingEnginePropertiesARM},
    {"vkGetPhysicalDeviceQueueFamilyDataGraphEngineOperationPropertiesARM", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceQueueFamilyDataGraphEngineOperationPropertiesARM},
    {"vkCmdSetAttachmentFeedbackLoopEnableEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetAttachmentFeedbackLoopEnableEXT},
    {"vkCmdSetLineStippleKHR", 2, (PFN_vkVoidFunction)t_vkCmdSetLineStippleKHR},
    {"vkGetPhysicalDeviceCalibrateableTimeDomainsKHR", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceCalibrateableTimeDomainsKHR},
    {"vkGetCalibratedTimestampsKHR", 2, (PFN_vkVoidFunction)t_vkGetCalibratedTimestampsKHR},
    {"vkCmdBindDescriptorSets2KHR", 2, (PFN_vkVoidFunction)t_vkCmdBindDescriptorSets2KHR},
    {"vkCmdPushConstants2KHR", 2, (PFN_vkVoidFunction)t_vkCmdPushConstants2KHR},
    {"vkCmdPushDescriptorSet2KHR", 2, (PFN_vkVoidFunction)t_vkCmdPushDescriptorSet2KHR},
    {"vkCmdPushDescriptorSetWithTemplate2KHR", 2, (PFN_vkVoidFunction)t_vkCmdPushDescriptorSetWithTemplate2KHR},
    {"vkCmdSetDescriptorBufferOffsets2EXT", 2, (PFN_vkVoidFunction)t_vkCmdSetDescriptorBufferOffsets2EXT},
    {"vkCmdBindDescriptorBufferEmbeddedSamplers2EXT", 2, (PFN_vkVoidFunction)t_vkCmdBindDescriptorBufferEmbeddedSamplers2EXT},
    {"vkCmdBindTileMemoryQCOM", 2, (PFN_vkVoidFunction)t_vkCmdBindTileMemoryQCOM},
    {"vkCmdCopyMemoryIndirectKHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyMemoryIndirectKHR},
    {"vkCmdCopyMemoryToImageIndirectKHR", 2, (PFN_vkVoidFunction)t_vkCmdCopyMemoryToImageIndirectKHR},
    {"vkCmdDecompressMemoryEXT", 2, (PFN_vkVoidFunction)t_vkCmdDecompressMemoryEXT},
    {"vkCmdDecompressMemoryIndirectCountEXT", 2, (PFN_vkVoidFunction)t_vkCmdDecompressMemoryIndirectCountEXT},
    {"vkGetClusterAccelerationStructureBuildSizesNV", 2, (PFN_vkVoidFunction)t_vkGetClusterAccelerationStructureBuildSizesNV},
    {"vkCmdBuildClusterAccelerationStructureIndirectNV", 2, (PFN_vkVoidFunction)t_vkCmdBuildClusterAccelerationStructureIndirectNV},
    {"vkGetPartitionedAccelerationStructuresBuildSizesNV", 2, (PFN_vkVoidFunction)t_vkGetPartitionedAccelerationStructuresBuildSizesNV},
    {"vkCmdBuildPartitionedAccelerationStructuresNV", 2, (PFN_vkVoidFunction)t_vkCmdBuildPartitionedAccelerationStructuresNV},
    {"vkGetGeneratedCommandsMemoryRequirementsEXT", 2, (PFN_vkVoidFunction)t_vkGetGeneratedCommandsMemoryRequirementsEXT},
    {"vkCmdPreprocessGeneratedCommandsEXT", 2, (PFN_vkVoidFunction)t_vkCmdPreprocessGeneratedCommandsEXT},
    {"vkCmdExecuteGeneratedCommandsEXT", 2, (PFN_vkVoidFunction)t_vkCmdExecuteGeneratedCommandsEXT},
    {"vkCreateIndirectCommandsLayoutEXT", 2, (PFN_vkVoidFunction)t_vkCreateIndirectCommandsLayoutEXT},
    {"vkDestroyIndirectCommandsLayoutEXT", 2, (PFN_vkVoidFunction)t_vkDestroyIndirectCommandsLayoutEXT},
    {"vkCreateIndirectExecutionSetEXT", 2, (PFN_vkVoidFunction)t_vkCreateIndirectExecutionSetEXT},
    {"vkDestroyIndirectExecutionSetEXT", 2, (PFN_vkVoidFunction)t_vkDestroyIndirectExecutionSetEXT},
    {"vkUpdateIndirectExecutionSetPipelineEXT", 2, (PFN_vkVoidFunction)t_vkUpdateIndirectExecutionSetPipelineEXT},
    {"vkUpdateIndirectExecutionSetShaderEXT", 2, (PFN_vkVoidFunction)t_vkUpdateIndirectExecutionSetShaderEXT},
    {"vkGetDeviceFaultReportsKHR", 2, (PFN_vkVoidFunction)t_vkGetDeviceFaultReportsKHR},
    {"vkGetDeviceFaultDebugInfoKHR", 2, (PFN_vkVoidFunction)t_vkGetDeviceFaultDebugInfoKHR},
    {"vkGetPhysicalDeviceCooperativeMatrixFlexibleDimensionsPropertiesNV", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceCooperativeMatrixFlexibleDimensionsPropertiesNV},
    {"vkEnumeratePhysicalDeviceQueueFamilyPerformanceCountersByRegionARM", 1, (PFN_vkVoidFunction)t_vkEnumeratePhysicalDeviceQueueFamilyPerformanceCountersByRegionARM},
    {"vkEnumeratePhysicalDeviceShaderInstrumentationMetricsARM", 1, (PFN_vkVoidFunction)t_vkEnumeratePhysicalDeviceShaderInstrumentationMetricsARM},
    {"vkCreateShaderInstrumentationARM", 2, (PFN_vkVoidFunction)t_vkCreateShaderInstrumentationARM},
    {"vkDestroyShaderInstrumentationARM", 2, (PFN_vkVoidFunction)t_vkDestroyShaderInstrumentationARM},
    {"vkCmdBeginShaderInstrumentationARM", 2, (PFN_vkVoidFunction)t_vkCmdBeginShaderInstrumentationARM},
    {"vkCmdEndShaderInstrumentationARM", 2, (PFN_vkVoidFunction)t_vkCmdEndShaderInstrumentationARM},
    {"vkGetShaderInstrumentationValuesARM", 2, (PFN_vkVoidFunction)t_vkGetShaderInstrumentationValuesARM},
    {"vkClearShaderInstrumentationMetricsARM", 2, (PFN_vkVoidFunction)t_vkClearShaderInstrumentationMetricsARM},
    {"vkCmdEndRendering2EXT", 2, (PFN_vkVoidFunction)t_vkCmdEndRendering2EXT},
    {"vkCmdBeginCustomResolveEXT", 2, (PFN_vkVoidFunction)t_vkCmdBeginCustomResolveEXT},
    {"vkCmdEndRendering2KHR", 2, (PFN_vkVoidFunction)t_vkCmdEndRendering2KHR},
    {"vkGetPhysicalDeviceQueueFamilyDataGraphOpticalFlowImageFormatsARM", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceQueueFamilyDataGraphOpticalFlowImageFormatsARM},
    {"vkCmdSetComputeOccupancyPriorityNV", 2, (PFN_vkVoidFunction)t_vkCmdSetComputeOccupancyPriorityNV},
    {"vkGetPhysicalDeviceCooperativeMatrixProperties2EXT", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceCooperativeMatrixProperties2EXT},
    {"vkGetPhysicalDeviceInternalHandleNV", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceInternalHandleNV},
    {"vkGetDeviceInternalHandleNV", 2, (PFN_vkVoidFunction)t_vkGetDeviceInternalHandleNV},
    {"vkGetQueueInternalHandleNV", 2, (PFN_vkVoidFunction)t_vkGetQueueInternalHandleNV},
    {"vkGetCommandBufferInternalHandleNV", 2, (PFN_vkVoidFunction)t_vkGetCommandBufferInternalHandleNV},
    {"vkCmdSetPrimitiveRestartIndexEXT", 2, (PFN_vkVoidFunction)t_vkCmdSetPrimitiveRestartIndexEXT},
    {"vkGetPhysicalDeviceCooperativeVectorPropertiesEXT", 1, (PFN_vkVoidFunction)t_vkGetPhysicalDeviceCooperativeVectorPropertiesEXT},
    {"vkConvertCooperativeVectorMatrixEXT", 2, (PFN_vkVoidFunction)t_vkConvertCooperativeVectorMatrixEXT},
    {"vkCmdConvertCooperativeVectorMatrixEXT", 2, (PFN_vkVoidFunction)t_vkCmdConvertCooperativeVectorMatrixEXT},
};
static const char *const instance_extensions[] = {
    "VK_NV_external_memory_capabilities",
    "VK_KHR_get_physical_device_properties2",
    "VK_EXT_validation_flags",
    "VK_KHR_device_group_creation",
    "VK_KHR_external_memory_capabilities",
    "VK_KHR_external_semaphore_capabilities",
    "VK_EXT_swapchain_colorspace",
    "VK_KHR_external_fence_capabilities",
    "VK_EXT_validation_features",
    "VK_KHR_portability_enumeration",
    "VK_NV_application_driver_state",
    "VK_GOOGLE_surfaceless_query",
    "VK_LUNARG_direct_driver_loading",
};
static const char *const device_extensions[] = {
    "VK_NV_glsl_shader",
    "VK_EXT_depth_range_unrestricted",
    "VK_KHR_sampler_mirror_clamp_to_edge",
    "VK_IMG_filter_cubic",
    "VK_AMD_rasterization_order",
    "VK_AMD_shader_trinary_minmax",
    "VK_AMD_shader_explicit_vertex_parameter",
    "VK_EXT_debug_marker",
    "VK_KHR_video_queue",
    "VK_KHR_video_decode_queue",
    "VK_AMD_gcn_shader",
    "VK_NV_dedicated_allocation",
    "VK_EXT_transform_feedback",
    "VK_NVX_binary_import",
    "VK_NVX_image_view_handle",
    "VK_AMD_draw_indirect_count",
    "VK_AMD_negative_viewport_height",
    "VK_AMD_gpu_shader_half_float",
    "VK_AMD_shader_ballot",
    "VK_KHR_video_encode_h264",
    "VK_KHR_video_encode_h265",
    "VK_KHR_video_decode_h264",
    "VK_AMD_texture_gather_bias_lod",
    "VK_AMD_shader_info",
    "VK_KHR_dynamic_rendering",
    "VK_AMD_shader_image_load_store_lod",
    "VK_NV_corner_sampled_image",
    "VK_KHR_multiview",
    "VK_IMG_format_pvrtc",
    "VK_NV_external_memory",
    "VK_KHR_device_group",
    "VK_KHR_shader_draw_parameters",
    "VK_EXT_shader_subgroup_ballot",
    "VK_EXT_shader_subgroup_vote",
    "VK_EXT_texture_compression_astc_hdr",
    "VK_EXT_astc_decode_mode",
    "VK_EXT_pipeline_robustness",
    "VK_KHR_maintenance1",
    "VK_KHR_external_memory",
    "VK_KHR_external_memory_fd",
    "VK_KHR_external_semaphore",
    "VK_KHR_external_semaphore_fd",
    "VK_KHR_push_descriptor",
    "VK_EXT_conditional_rendering",
    "VK_KHR_shader_float16_int8",
    "VK_KHR_16bit_storage",
    "VK_KHR_descriptor_update_template",
    "VK_NV_clip_space_w_scaling",
    "VK_NV_sample_mask_override_coverage",
    "VK_NV_geometry_shader_passthrough",
    "VK_NV_viewport_array2",
    "VK_NVX_multiview_per_view_attributes",
    "VK_NV_viewport_swizzle",
    "VK_EXT_discard_rectangles",
    "VK_EXT_conservative_rasterization",
    "VK_EXT_depth_clip_enable",
    "VK_KHR_imageless_framebuffer",
    "VK_KHR_create_renderpass2",
    "VK_IMG_relaxed_line_rasterization",
    "VK_KHR_external_fence",
    "VK_KHR_external_fence_fd",
    "VK_KHR_performance_query",
    "VK_KHR_maintenance2",
    "VK_KHR_variable_pointers",
    "VK_EXT_external_memory_dma_buf",
    "VK_EXT_queue_family_foreign",
    "VK_KHR_dedicated_allocation",
    "VK_EXT_sampler_filter_minmax",
    "VK_KHR_storage_buffer_storage_class",
    "VK_AMD_gpu_shader_int16",
    "VK_AMD_gpa_interface",
    "VK_EXT_descriptor_heap",
    "VK_AMD_mixed_attachment_samples",
    "VK_AMD_shader_fragment_mask",
    "VK_EXT_inline_uniform_block",
    "VK_EXT_shader_stencil_export",
    "VK_KHR_shader_bfloat16",
    "VK_EXT_sample_locations",
    "VK_KHR_relaxed_block_layout",
    "VK_KHR_get_memory_requirements2",
    "VK_KHR_image_format_list",
    "VK_EXT_blend_operation_advanced",
    "VK_NV_fragment_coverage_to_color",
    "VK_KHR_acceleration_structure",
    "VK_KHR_ray_tracing_pipeline",
    "VK_KHR_ray_query",
    "VK_NV_framebuffer_mixed_samples",
    "VK_NV_fill_rectangle",
    "VK_NV_shader_sm_builtins",
    "VK_EXT_post_depth_coverage",
    "VK_KHR_sampler_ycbcr_conversion",
    "VK_KHR_bind_memory2",
    "VK_EXT_image_drm_format_modifier",
    "VK_EXT_validation_cache",
    "VK_EXT_descriptor_indexing",
    "VK_EXT_shader_viewport_index_layer",
    "VK_NV_shading_rate_image",
    "VK_NV_ray_tracing",
    "VK_NV_representative_fragment_test",
    "VK_KHR_maintenance3",
    "VK_KHR_draw_indirect_count",
    "VK_EXT_filter_cubic",
    "VK_QCOM_render_pass_shader_resolve",
    "VK_QCOM_cooperative_matrix_conversion",
    "VK_QCOM_elapsed_timer_query",
    "VK_EXT_global_priority",
    "VK_KHR_shader_subgroup_extended_types",
    "VK_KHR_8bit_storage",
    "VK_EXT_external_memory_host",
    "VK_AMD_buffer_marker",
    "VK_KHR_shader_atomic_int64",
    "VK_KHR_shader_clock",
    "VK_AMD_pipeline_compiler_control",
    "VK_EXT_calibrated_timestamps",
    "VK_AMD_shader_core_properties",
    "VK_KHR_video_decode_h265",
    "VK_KHR_global_priority",
    "VK_AMD_memory_overallocation_behavior",
    "VK_EXT_vertex_attribute_divisor",
    "VK_EXT_pipeline_creation_feedback",
    "VK_KHR_driver_properties",
    "VK_KHR_shader_float_controls",
    "VK_NV_shader_subgroup_partitioned",
    "VK_KHR_depth_stencil_resolve",
    "VK_KHR_swapchain_mutable_format",
    "VK_NV_compute_shader_derivatives",
    "VK_NV_mesh_shader",
    "VK_NV_fragment_shader_barycentric",
    "VK_NV_shader_image_footprint",
    "VK_NV_scissor_exclusive",
    "VK_NV_device_diagnostic_checkpoints",
    "VK_KHR_timeline_semaphore",
    "VK_INTEL_shader_integer_functions2",
    "VK_INTEL_performance_query",
    "VK_KHR_vulkan_memory_model",
    "VK_EXT_pci_bus_info",
    "VK_KHR_shader_terminate_invocation",
    "VK_EXT_fragment_density_map",
    "VK_EXT_scalar_block_layout",
    "VK_GOOGLE_hlsl_functionality1",
    "VK_GOOGLE_decorate_string",
    "VK_EXT_subgroup_size_control",
    "VK_KHR_fragment_shading_rate",
    "VK_AMD_shader_core_properties2",
    "VK_AMD_device_coherent_memory",
    "VK_KHR_shader_constant_data",
    "VK_KHR_dynamic_rendering_local_read",
    "VK_KHR_shader_abort",
    "VK_EXT_shader_image_atomic_int64",
    "VK_KHR_shader_quad_control",
    "VK_KHR_spirv_1_4",
    "VK_EXT_memory_budget",
    "VK_EXT_memory_priority",
    "VK_NV_dedicated_allocation_image_aliasing",
    "VK_KHR_separate_depth_stencil_layouts",
    "VK_EXT_buffer_device_address",
    "VK_EXT_tooling_info",
    "VK_EXT_separate_stencil_usage",
    "VK_NV_cooperative_matrix",
    "VK_NV_coverage_reduction_mode",
    "VK_EXT_fragment_shader_interlock",
    "VK_EXT_ycbcr_image_arrays",
    "VK_KHR_uniform_buffer_standard_layout",
    "VK_EXT_provoking_vertex",
    "VK_KHR_buffer_device_address",
    "VK_EXT_line_rasterization",
    "VK_EXT_shader_atomic_float",
    "VK_EXT_host_query_reset",
    "VK_EXT_index_type_uint8",
    "VK_EXT_extended_dynamic_state",
    "VK_KHR_deferred_host_operations",
    "VK_KHR_pipeline_executable_properties",
    "VK_EXT_host_image_copy",
    "VK_KHR_map_memory2",
    "VK_EXT_map_memory_placed",
    "VK_EXT_shader_atomic_float2",
    "VK_EXT_shader_demote_to_helper_invocation",
    "VK_NV_device_generated_commands",
    "VK_NV_inherited_viewport_scissor",
    "VK_KHR_shader_integer_dot_product",
    "VK_EXT_texel_buffer_alignment",
    "VK_QCOM_render_pass_transform",
    "VK_EXT_depth_bias_control",
    "VK_EXT_robustness2",
    "VK_EXT_custom_border_color",
    "VK_EXT_texture_compression_astc_3d",
    "VK_GOOGLE_user_type",
    "VK_KHR_pipeline_library",
    "VK_KHR_shader_non_semantic_info",
    "VK_EXT_private_data",
    "VK_EXT_pipeline_creation_cache_control",
    "VK_KHR_video_encode_queue",
    "VK_NV_device_diagnostics_config",
    "VK_QCOM_render_pass_store_ops",
    "VK_QCOM_queue_perf_hint",
    "VK_QCOM_image_processing3",
    "VK_QCOM_shader_multiple_wait_queues",
    "VK_EXT_shader_split_barrier",
    "VK_QCOM_tile_shading",
    "VK_KHR_synchronization2",
    "VK_EXT_descriptor_buffer",
    "VK_KHR_device_address_commands",
    "VK_EXT_graphics_pipeline_library",
    "VK_AMD_shader_early_and_late_fragment_tests",
    "VK_KHR_fragment_shader_barycentric",
    "VK_KHR_shader_subgroup_uniform_control_flow",
    "VK_KHR_zero_initialize_workgroup_memory",
    "VK_NV_fragment_shading_rate_enums",
    "VK_NV_ray_tracing_motion_blur",
    "VK_EXT_mesh_shader",
    "VK_EXT_ycbcr_2plane_444_formats",
    "VK_EXT_fragment_density_map2",
    "VK_QCOM_rotated_copy_commands",
    "VK_EXT_image_robustness",
    "VK_KHR_workgroup_memory_explicit_layout",
    "VK_KHR_copy_commands2",
    "VK_EXT_image_compression_control",
    "VK_EXT_attachment_feedback_loop_layout",
    "VK_EXT_4444_formats",
    "VK_EXT_device_fault",
    "VK_ARM_rasterization_order_attachment_access",
    "VK_EXT_rgba10x6_formats",
    "VK_VALVE_mutable_descriptor_type",
    "VK_EXT_vertex_input_dynamic_state",
    "VK_EXT_physical_device_drm",
    "VK_EXT_device_address_binding_report",
    "VK_EXT_depth_clip_control",
    "VK_EXT_primitive_topology_list_restart",
    "VK_KHR_format_feature_flags2",
    "VK_HUAWEI_subpass_shading",
    "VK_HUAWEI_invocation_mask",
    "VK_NV_external_memory_rdma",
    "VK_EXT_pipeline_properties",
    "VK_EXT_multisampled_render_to_single_sampled",
    "VK_EXT_extended_dynamic_state2",
    "VK_EXT_color_write_enable",
    "VK_EXT_primitives_generated_query",
    "VK_KHR_ray_tracing_maintenance1",
    "VK_KHR_shader_untyped_pointers",
    "VK_EXT_global_priority_query",
    "VK_VALVE_video_encode_rgb_conversion",
    "VK_EXT_image_view_min_lod",
    "VK_EXT_multi_draw",
    "VK_EXT_image_2d_view_of_3d",
    "VK_EXT_shader_tile_image",
    "VK_EXT_opacity_micromap",
    "VK_EXT_load_store_op_none",
    "VK_HUAWEI_cluster_culling_shader",
    "VK_EXT_border_color_swizzle",
    "VK_EXT_pageable_device_local_memory",
    "VK_KHR_maintenance4",
    "VK_ARM_shader_core_properties",
    "VK_KHR_shader_subgroup_rotate",
    "VK_ARM_scheduling_controls",
    "VK_EXT_image_sliced_view_of_3d",
    "VK_VALVE_descriptor_set_host_mapping",
    "VK_EXT_depth_clamp_zero_one",
    "VK_EXT_non_seamless_cube_map",
    "VK_ARM_render_pass_striped",
    "VK_QCOM_fragment_density_map_offset",
    "VK_NV_copy_memory_indirect",
    "VK_NV_memory_decompression",
    "VK_NV_device_generated_commands_compute",
    "VK_NV_ray_tracing_linear_swept_spheres",
    "VK_NV_linear_color_attachment",
    "VK_KHR_shader_maximal_reconvergence",
    "VK_EXT_image_compression_control_swapchain",
    "VK_QCOM_image_processing",
    "VK_EXT_nested_command_buffer",
    "VK_EXT_external_memory_acquire_unmodified",
    "VK_EXT_extended_dynamic_state3",
    "VK_EXT_subpass_merge_feedback",
    "VK_ARM_tensors",
    "VK_EXT_shader_module_identifier",
    "VK_EXT_rasterization_order_attachment_access",
    "VK_NV_optical_flow",
    "VK_EXT_legacy_dithering",
    "VK_EXT_pipeline_protected_access",
    "VK_KHR_maintenance5",
    "VK_KHR_ray_tracing_position_fetch",
    "VK_EXT_shader_object",
    "VK_KHR_pipeline_binary",
    "VK_QCOM_tile_properties",
    "VK_SEC_amigo_profiling",
    "VK_QCOM_multiview_per_view_viewports",
    "VK_NV_ray_tracing_invocation_reorder",
    "VK_NV_cooperative_vector",
    "VK_NV_extended_sparse_address_space",
    "VK_EXT_mutable_descriptor_type",
    "VK_EXT_legacy_vertex_attributes",
    "VK_ARM_shader_core_builtins",
    "VK_EXT_pipeline_library_group_handles",
    "VK_EXT_dynamic_rendering_unused_attachments",
    "VK_KHR_internally_synchronized_queues",
    "VK_KHR_cooperative_matrix",
    "VK_ARM_data_graph",
    "VK_ARM_data_graph_instruction_set_tosa",
    "VK_QCOM_multiview_per_view_render_areas",
    "VK_KHR_compute_shader_derivatives",
    "VK_KHR_video_decode_av1",
    "VK_KHR_video_encode_av1",
    "VK_KHR_video_decode_vp9",
    "VK_KHR_video_maintenance1",
    "VK_NV_per_stage_descriptor_set",
    "VK_QCOM_image_processing2",
    "VK_QCOM_filter_cubic_weights",
    "VK_QCOM_ycbcr_degamma",
    "VK_QCOM_filter_cubic_clamp",
    "VK_EXT_attachment_feedback_loop_dynamic_state",
    "VK_KHR_vertex_attribute_divisor",
    "VK_KHR_load_store_op_none",
    "VK_KHR_unified_image_layouts",
    "VK_KHR_shader_float_controls2",
    "VK_MSFT_layered_driver",
    "VK_KHR_index_type_uint8",
    "VK_KHR_line_rasterization",
    "VK_KHR_calibrated_timestamps",
    "VK_KHR_shader_expect_assume",
    "VK_KHR_maintenance6",
    "VK_NV_descriptor_pool_overallocation",
    "VK_QCOM_tile_memory_heap",
    "VK_KHR_copy_memory_indirect",
    "VK_EXT_memory_decompression",
    "VK_KHR_video_encode_intra_refresh",
    "VK_KHR_video_encode_quantization_map",
    "VK_NV_raw_access_chains",
    "VK_KHR_shader_relaxed_extended_instruction",
    "VK_NV_command_buffer_inheritance",
    "VK_KHR_maintenance7",
    "VK_NV_shader_atomic_float16_vector",
    "VK_EXT_shader_replicated_composites",
    "VK_ARM_tensor_controls",
    "VK_EXT_shader_float8",
    "VK_NV_ray_tracing_validation",
    "VK_NV_cluster_acceleration_structure",
    "VK_NV_partitioned_acceleration_structure",
    "VK_EXT_device_generated_commands",
    "VK_KHR_device_fault",
    "VK_KHR_maintenance8",
    "VK_MESA_image_alignment_control",
    "VK_KHR_shader_fma",
    "VK_NV_push_constant_bank",
    "VK_EXT_ray_tracing_invocation_reorder",
    "VK_EXT_depth_clamp_control",
    "VK_KHR_maintenance9",
    "VK_KHR_video_maintenance2",
    "VK_HUAWEI_hdr_vivid",
    "VK_NV_cooperative_matrix2",
    "VK_ARM_pipeline_opacity_micromap",
    "VK_KHR_video_encode_feedback2",
    "VK_IMG_filter_linear_2d",
    "VK_KHR_depth_clamp_zero_one",
    "VK_ARM_performance_counters_by_region",
    "VK_ARM_shader_instrumentation",
    "VK_EXT_vertex_attribute_robustness",
    "VK_ARM_format_pack",
    "VK_VALVE_fragment_density_map_layered",
    "VK_KHR_robustness2",
    "VK_NV_present_metering",
    "VK_EXT_multisampled_render_to_swapchain",
    "VK_EXT_fragment_density_map_offset",
    "VK_EXT_zero_initialize_device_memory",
    "VK_KHR_opacity_micromap",
    "VK_EXT_shader_64bit_indexing",
    "VK_EXT_custom_resolve",
    "VK_QCOM_data_graph_model",
    "VK_KHR_maintenance10",
    "VK_ARM_data_graph_optical_flow",
    "VK_EXT_shader_long_vector",
    "VK_SEC_pipeline_cache_incremental_mode",
    "VK_EXT_shader_uniform_buffer_unsized_array",
    "VK_NV_compute_occupancy_priority",
    "VK_KHR_pipeline_library_group_handles",
    "VK_KHR_maintenance11",
    "VK_EXT_cooperative_matrix_maintenance1",
    "VK_EXT_shader_subgroup_partitioned",
    "VK_NV_internal_handle",
    "VK_KHR_extended_flags",
    "VK_ARM_cooperative_matrix_layouts",
    "VK_EXT_shader_ocp_microscaling_types",
    "VK_VALVE_shader_mixed_float_dot_product",
    "VK_SEC_throttle_hint",
    "VK_ARM_data_graph_neural_accelerator_statistics",
    "VK_EXT_external_semaphore_drm_syncobj",
    "VK_EXT_primitive_restart_index",
    "VK_EXT_vertex_address_binding_unrestricted",
    "VK_KHR_maintenance12",
    "VK_EXT_image_tiling_control",
    "VK_NV_cooperative_matrix_decode_vector",
    "VK_EXT_cooperative_vector",
    "VK_EXT_shader_early_and_late_fragment_tests",
    "VK_NV_private_data_base_handle",
    "VK_INTEL_device_info",
    "VK_VALVE_buffer_device_address_allocation_alignment",
    "VK_NV_ycbcr_image_mipmaps",
    "VK_NV_video_encode_downsampled_pictures",
    "VK_NV_video_encode_rate_limited_quantization_map",
    "VK_GOOGLE_hdr_smpte_st_209450_metadata",
};
